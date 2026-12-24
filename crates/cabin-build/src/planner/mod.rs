use crate::error::{BuildError, IncompatibleLanguageStandardError, PlannedStandardError};
use crate::graph::{BuildGraph, CompileCommand, InterfaceViolationKind, StandardViolation};
use cabin_core::{
    AssemblySyntax, InterfaceStandardSource, LanguageStandard, Package, ResolvedCompilerWrapper,
    ResolvedLanguageStandards, ResolvedProfile, ResolvedProfileFlags, ResolvedToolchain,
    SourceLanguage, StandardFlagConflict, Target, TargetKind, classify_source,
    link_driver_language, macro_name,
};
use cabin_driver::{
    ArchiveAction, AssembleAction, BuildAction, CollateAction, CollateUnit, CompileAction,
    CompileArguments, CompileMode, Dialect, LinkAction, LinkOutput, ModuleFormat, PchFormat,
    PchUse, PrecompiledHeader, SharedLibraryFormat,
};
use cabin_workspace::PackageGraph;
use camino::Utf8PathBuf;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use vstd::prelude::verus_verify;

mod build_dependencies;
#[cfg_attr(verus_only, verus::untrusted)]
mod header_units;
mod lowering;
#[cfg_attr(verus_only, verus::untrusted)]
mod scopes;
#[cfg_attr(verus_only, verus::untrusted)]
mod sources;
#[vstd::prelude::verus_verify]
mod std_module;

pub use build_dependencies::{
    BuildScriptInputs, build_script_inputs, select_build_dependency_targets,
};
mod shadowing;
#[cfg(test)]
mod tests;

use self::lowering::{
    collect_interface, collect_link_libs, collect_link_names, collect_system_link_args,
    compile_dispatch, dependencies_of, depfile_path, is_plugin, kind_of, library_export,
    link_closure, loaded_libraries, object_path, promote_dir, record_command,
    resolve_target_dep_edge, topo_sort_targets,
};
use self::sources::{Place, SourceKind, check_manifest_sources, classify};
#[cfg(verus_only)]
pub use self::sources::{placed_at, planned, planned_paths, requested_paths};

/// Reference to a manifest target - one of the `[target.<name>]`
/// declarations in a package's `cabin.toml`.  May be qualified
/// `package:target` or unqualified `target`.  Resolution against a
/// [`PackageGraph`] happens in the planner.
///
/// This is the *manifest-target* selector.  It has nothing to do
/// with the platform target a `--target` triple (e.g.
/// `x86_64-unknown-linux-gnu`) names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestTargetSelector {
    pub package: Option<String>,
    pub name: String,
}

impl ManifestTargetSelector {
    /// Parse a `package:target` or bare `target` string.  Unknown formats
    /// (multiple `:`s) are accepted and surfaced later by resolution
    /// errors.
    pub fn parse(s: &str) -> Self {
        match s.split_once(':') {
            Some((pkg, tgt)) => Self {
                package: Some(pkg.to_owned()),
                name: tgt.to_owned(),
            },
            None => Self {
                package: None,
                name: s.to_owned(),
            },
        }
    }
}

/// What pkg-config gives a library target a build script takes from
/// the system instead of building it.  Consumers receive this interface
/// beside the include dirs and `interface-defines` the script reports,
/// and every link that reaches the target takes its link arguments.
#[derive(Debug, Default)]
#[verus_verify]
pub struct SystemTargetInterface {
    /// Include dirs passed as plain `-I`: compiler default dirs such as
    /// `/usr/include`, which a system search path would move ahead of
    /// the compiler's own headers, breaking `#include_next`.
    pub include_dirs: Vec<Utf8PathBuf>,
    /// Include dirs passed as system search paths (`-isystem` /
    /// `/external:I`), like a registry package's.
    pub system_include_dirs: Vec<Utf8PathBuf>,
    /// Preprocessor definitions for consumers' compiles, with the
    /// conflict check `interface-defines` get.
    pub defines: Vec<String>,
    /// Other arguments every consumer's compiles take, verbatim, ahead
    /// of the consumer's standard, profile, and own flags.
    pub compile_args: Vec<String>,
    /// Arguments every link that reaches the target takes, verbatim and
    /// in the provider's order, after the archives and the linking
    /// package's own `ldflags`.
    pub link_args: Vec<String>,
}

/// A package's build script, which a build-context plan builds as an
/// executable of the package.  The package's `[profile]` flags and
/// language standards describe its targets and do not reach the script.
/// It compiles as C11 or C++17, moved into the range the libraries it
/// sees accept, and takes no part in the post-resolution
/// standard-compatibility check ([`crate::standard_compat`]): no
/// manifest field sets its standard or opts one of its edges out.  So
/// what that check alone refuses does not stop a script: an interface
/// `"none"`, and under a script written in C, a C++ library that
/// declares no C interface.
#[derive(Debug)]
pub struct BuildScript {
    /// Index in `graph.packages`.
    pub package: usize,
    /// Whether the script prepares the package's build-context units
    /// instead of its target-context ones.  Each links what its own
    /// context's `[build-dependencies]` select, so a package built in
    /// both contexts has an executable for each.
    pub build_context: bool,
    /// `build.c` or `build.cpp`, relative to the manifest directory.
    pub source: Utf8PathBuf,
    /// The library targets the script links, by `graph.packages` index
    /// and target name ([`build_script_inputs`]).
    pub libraries: Vec<(usize, String)>,
    /// The flags the script's compile and link take, where a target
    /// takes its package's.
    pub flags: ResolvedProfileFlags,
}

/// [`BuildScript::name`] of the script preparing units of the build
/// context, or of the target context.
#[must_use]
pub fn script_name(build_context: bool) -> &'static str {
    if build_context {
        "build script (build machine)"
    } else {
        "build script"
    }
}

impl BuildScript {
    /// What names the script beside its package: in
    /// [`BuildGraph::target_outputs`], where its executable is, and in
    /// diagnostics.  The space keeps it apart from every target name.
    #[must_use]
    pub fn name(&self) -> &'static str {
        script_name(self.build_context)
    }

    /// The entry of [`crate::layout::BUILD_SCRIPT_DIR`], in the package's
    /// build-context output directory, holding the script's executable
    /// and objects.
    fn dir(&self) -> &'static str {
        if self.build_context {
            crate::layout::BUILD_CONTEXT_DIR
        } else {
            "target"
        }
    }
}

/// What a package's build script reported for one target of the
/// package, which the planner applies as though the manifest declared
/// it.
#[derive(Debug, Default)]
#[verus_verify]
pub struct BuildScriptOutput {
    /// Absolute include dirs, after the target's `include-dirs`.
    pub include_dirs: Vec<Utf8PathBuf>,
    /// Further `defines`.
    pub defines: Vec<String>,
    /// Further `interface-defines`.
    pub interface_defines: Vec<String>,
    /// Sources the script generated, relative to its output directory
    /// ([`crate::layout::BUILD_SCRIPT_OUT_DIR`]) and compiled after the
    /// target's own.  The languages a target is checked for, as a
    /// consumer and as a dependency, stay those of the sources its
    /// manifest lists, which is all the registry index derives a
    /// published package's from.
    pub sources: Vec<Utf8PathBuf>,
    /// The script supplies this library: nothing of the target is
    /// compiled or archived, its manifest's `include-dirs` and
    /// `interface-defines` do not reach what depends on it, and a link
    /// takes [`Self::link_files`] where the target's archive would go.
    pub external: bool,
    /// Absolute library files, in link order.
    pub link_files: Vec<Utf8PathBuf>,
    /// The pkg-config modules the script names for the library, each
    /// with its version requirement, empty for none, in the script's
    /// order.
    pub pkg_config: Vec<(String, String)>,
    /// What [`Self::pkg_config`] gives the library, which whoever runs
    /// the script fills in by asking pkg-config.
    pub provided: SystemTargetInterface,
}

/// Inputs to the build planner.
// Independent inputs that happen to be booleans, not a state machine.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug)]
pub struct PlanRequest<'a> {
    pub graph: &'a PackageGraph,
    /// Resolved C/C++ toolchain.  The planner picks the compile
    /// driver per source language (`toolchain.cc` for `.c`,
    /// `toolchain.cxx` for `.cc` / `.cpp` / `.cxx` / `.c++` / `.C`)
    /// and the link driver per executable (C when its linked objects
    /// came from C sources and none from C++, otherwise the lead
    /// compiler).
    /// `toolchain.ar.path()` drives archive commands.
    pub toolchain: &'a ResolvedToolchain,
    /// Header units need a known C++ driver even without a named-module scanner.
    pub cxx_identity: Option<&'a cabin_core::CompilerIdentity>,
    /// The absolute directories where GCC or MSVC searches for headers
    /// under the settings in a command, in order. Asked only for header units, which these
    /// name by where they find the header.
    pub include_dirs: fn(ModuleFormat, &[String]) -> Vec<Utf8PathBuf>,
    /// Per-package resolved build flags.  Missing entries fall
    /// back to an empty [`ResolvedProfileFlags`]; the planner does
    /// not require every package to be present so consumers can
    /// resolve flags lazily for the selected closure only.
    pub build_flags: &'a HashMap<usize, ResolvedProfileFlags>,
    /// Per-package effective language standards.  Missing entries
    /// resolve to no package-level standards, mirroring
    /// `build_flags`; a compile of a language with no effective
    /// standard is then rejected at its compile site.
    pub language_standards: &'a HashMap<usize, ResolvedLanguageStandards>,
    /// Per-package standard-flag conflict candidates, detected by
    /// the CLI on the manifest-derived flags *before* env
    /// augmentation (so `CFLAGS` / `CXXFLAGS` stay exempt).  The
    /// planner records a violation for each planned compile a
    /// candidate's scope covers; candidates whose scope is never
    /// planned (an unbuilt sibling target) gate nothing.
    pub standard_flag_conflicts: &'a HashMap<usize, Vec<StandardFlagConflict>>,
    /// The build scripts to build.  Only a build-context plan
    /// (`build_context`) has any: a script runs on the build machine.
    pub build_scripts: &'a [BuildScript],
    /// What the build scripts that have run reported for this plan's
    /// context, keyed by `graph.packages` index and target name.  Each
    /// that has run also has an entry under its own name
    /// ([`script_name`]).
    pub build_script_outputs: &'a HashMap<(usize, String), BuildScriptOutput>,
    /// Absolute [`crate::layout::platform_dir`] of the target context's
    /// platform, which a build-context plan shares; the profile's
    /// outputs go under it.
    pub build_dir: PathBuf,
    /// The platform the build is for - the build machine, or the
    /// `--target` triple - against which `cfg(...)` dependency edges and
    /// `[target.'cfg(...)'.sources]` select what each target compiles.
    pub platform: cabin_core::TargetPlatform,
    /// The triple every compile, assemble, and link command passes as
    /// `--target=` to a Clang-family driver; `None` keeps the drivers'
    /// default (a native build, or a compiler with a fixed target).
    pub clang_target: Option<String>,
    /// The sysroot every GNU/Clang compile, assemble, and link
    /// command passes; `None` keeps the drivers' default.
    pub sysroot: Option<cabin_core::Sysroot>,
    /// Whether this plan builds the build context: tools for the
    /// build machine, whose units land under
    /// `<profile>/build-machine/packages` instead of
    /// `<profile>/packages` so they never share products with the
    /// target context's units of the same package.
    pub build_context: bool,
    /// Resolved build profile.  Drives compile flags and the per-
    /// profile output directory.
    pub profile: ResolvedProfile,
    /// Specific manifest targets to build, plus their transitive
    /// deps.  `None` selects every default-buildable target of the
    /// selected packages whose required features are enabled.
    pub selected: Option<Vec<ManifestTargetSelector>>,
    /// Indices of `graph.packages` to build: the workspace package
    /// selection, or a build-context plan's build-dependency roots.
    /// `None` means "use the graph's primary set".  When `Some`,
    /// default-target enumeration narrows to the supplied indices
    /// and unqualified selectors in `selected` resolve only among
    /// them; a `package:target` selector resolves against the whole
    /// graph.
    pub selected_packages: Option<&'a [usize]>,
    /// Optional compiler wrapper applied to every C and C++
    /// compile command.  The Ninja `command` field is prefixed with
    /// the wrapper executable; the matching `compile_commands.json`
    /// entry stays *unwrapped* so clangd / IDE tooling
    /// keeps seeing the underlying compiler.  Link and archive
    /// commands are never wrapped.
    pub compiler_wrapper: Option<&'a ResolvedCompilerWrapper>,
    /// Compiler command-line dialect for this build.  Selected from
    /// the detected C++ compiler (MSVC drives the `cl.exe` dialect).
    /// Governs object and archive naming (`.o` vs `.obj`, `lib<x>.a`
    /// vs `<x>.lib`), executable naming together with `platform`
    /// (`<x>.exe` under MSVC or for Windows), and the spelling of
    /// every compile / assemble / archive / link command the
    /// lowering emits.
    pub dialect: Dialect,
    /// Whether `toolchain.ar` splits a response file like a command line
    /// when it runs on Windows
    /// ([`cabin_core::ArchiverIdentity::windows_rsp_quoting`]).
    pub archiver_windows_rsp_quoting: bool,
    /// Whether the C++ compiler takes `/Zc:__cplusplus`
    /// ([`cabin_core::CompilerIdentity::zc_cplusplus`]), which every
    /// C++ compile then passes
    /// ([`cabin_driver::CompileArguments::zc_cplusplus`]).
    pub zc_cplusplus: bool,
    /// Whether the MSVC-dialect compilers accept the `/external:I`
    /// block ([`crate::msvc_external_includes_supported`]).  When
    /// `false` on an MSVC build, the planner collapses the system
    /// include bucket into the plain `/I` list instead of emitting a
    /// switch an old `cl` would reject.  Ignored by the GCC/Clang
    /// dialect, where `-isystem` is part of the base command line.
    pub msvc_external_includes: bool,
    /// The languages whose MSVC-dialect compiler is `clang-cl`
    /// ([`crate::clang_cl_languages`]), which spells an instruction set
    /// as `-m<name>` where `cl.exe` takes `/arch:`
    /// ([`cabin_driver::CompileAction::clang_cl`]).  Their compiles can
    /// also write a depfile
    /// ([`cabin_driver::CompileAction::clang_depfile`]).  Ignored by the
    /// GCC/Clang dialect.
    pub clang_cl: Vec<SourceLanguage>,
    /// The languages whose compiler is GCC ([`crate::gcc_languages`]),
    /// the only one that takes `-ffloat-store`
    /// ([`cabin_driver::CompileArguments::float_store`]).
    pub gcc: Vec<SourceLanguage>,
    /// How the C++ compiler builds C++ modules, or why it cannot.
    /// Read only when a planned target declares or imports one.
    pub modules: Result<cabin_driver::ModuleSupport, String>,
    /// Discover the installed standard module for compiles with the given
    /// [`cabin_driver::std_module::settings`] in Ninja's working directory.
    /// Read only when a planned target enables `import-std`.
    pub std_module: fn(
        cabin_driver::ModuleFormat,
        &CompileAction,
        &camino::Utf8Path,
    ) -> Result<cabin_driver::std_module::StdModule, String>,
    /// Does this C++ compile select the library used by the standard module?
    pub std_runtime: fn(cabin_driver::ModuleFormat, &[String], &camino::Utf8Path) -> bool,
    /// How each language's compiler precompiles a header
    /// ([`crate::pch_formats`]); `None` under `--no-pch`, when no
    /// compile reads one or names one.
    pub pch: Option<Vec<(SourceLanguage, cabin_driver::PchFormat)>>,
    /// Per-package enabled feature names from the cross-package
    /// feature resolver, keyed by `graph.packages` index.  Gates
    /// targets that declare `required-features`: default
    /// enumeration skips a target whose required features are not
    /// all enabled, while naming one explicitly (a selector or a
    /// `deps` entry) is a hard error.  `None` (and missing
    /// entries) mean "no features enabled" for gating purposes.
    pub enabled_features: Option<&'a HashMap<usize, BTreeSet<String>>>,
    /// Per-package names of the `optional = true` dependencies the
    /// feature resolver enabled in this plan's context, keyed by
    /// `graph.packages` index.  A `deps` entry resolves through an
    /// optional dependency only when its own package enables it here;
    /// `None` (and missing entries) mean none is enabled.
    pub enabled_optional_deps: Option<&'a HashMap<usize, BTreeSet<String>>>,
    /// Whether the post-resolution standard-compatibility check runs
    /// over the resolved target graph ([`crate::standard_compat`]).
    /// The build / check / run / test commands set it; `cabin tidy`
    /// leaves it `false`, and then the graph's
    /// `standard_compat_violations` stay empty.
    pub standard_compat: bool,
    /// Build each selected target for an installation, which holds
    /// programs in `bin` and what they link or load in `lib`: a
    /// program or shared library finds the shared libraries it loads
    /// from where it is itself, and each selected library comes with
    /// every library a link with it names, described in
    /// [`BuildGraph::exports`].
    pub export: bool,
}

impl PlanRequest<'_> {
    /// The optional dependencies `package` enables in this plan's
    /// context.
    fn enabled_optional_deps_of(&self, package: usize) -> &BTreeSet<String> {
        static NONE: BTreeSet<String> = BTreeSet::new();
        self.enabled_optional_deps
            .and_then(|enabled| enabled.get(&package))
            .unwrap_or(&NONE)
    }

    /// The `kind` dependency edges of `package` this plan's context
    /// makes active ([`PackageGraph::active_edges`]).  The build
    /// context activates no dev dependency, whatever the graph the
    /// target context shares with it holds.
    pub(crate) fn active_edges(
        &self,
        package: usize,
        kind: cabin_core::DependencyKind,
    ) -> impl Iterator<Item = &cabin_workspace::DependencyEdge> {
        let enabled = self.enabled_optional_deps_of(package);
        let dev_in_build_context = self.build_context && kind == cabin_core::DependencyKind::Dev;
        self.graph
            .active_edges(package, kind, &self.platform, enabled)
            .filter(move |_| !dev_in_build_context)
    }
}

/// One declared or generated source resolved to its absolute path and the
/// per-target object path it compiles to.
#[verus_verify]
struct PreparedSource {
    abs_source: Utf8PathBuf,
    object: Utf8PathBuf,
    language: SourceLanguage,
    importable: bool,
    instruction_sets: Vec<cabin_core::InstructionSet>,
    header_units: Vec<String>,
    /// Named in `pch-exclude`.
    pch_excluded: bool,
    /// Its place among the target's sources.
    index: usize,
}

struct PreparedAssembly {
    abs_source: Utf8PathBuf,
    object: Utf8PathBuf,
    syntax: AssemblySyntax,
    /// Its place among the target's sources.
    index: usize,
}

/// Plan a build for the requested package graph.
///
/// # Errors
/// Returns a [`BuildError`] when the request cannot be turned into
/// a valid graph: [`BuildError::NonUtf8Path`] when the build directory
/// or a package's manifest directory is not valid UTF-8 and so cannot
/// anchor the UTF-8 build model; [`BuildError::EmptySelectedPackages`]
/// when the default selection yields no C/C++ targets and the request
/// holds no build script; selection
/// and dependency-resolution errors ([`BuildError::UnknownTargetReference`],
/// [`BuildError::AmbiguousTarget`], [`BuildError::UnknownPackageInTargetSelector`],
/// [`BuildError::UnknownTargetInPackage`],
/// [`BuildError::AmbiguousLibraryTargetInDependency`],
/// [`BuildError::NoLibraryTargetInDependency`],
/// [`BuildError::DevDependencyNotActive`]); required-feature gating
/// errors ([`BuildError::TargetRequiresFeatures`],
/// [`BuildError::TargetDepRequiresFeatures`],
/// [`BuildError::AllDefaultTargetsRequireFeatures`]);
/// [`BuildError::PackageNameCollidesWithScope`] when one planned
/// package's bare name is another planned package's scope;
/// [`BuildError::DependencyCycle`]
/// when the target dependency graph contains a cycle;
/// [`BuildError::StandardHeaderShadowing`] when a registry dependency's
/// include dir holds a file named like a standard header; and per-target
/// source errors ([`BuildError::UnrecognizedSourceExtension`],
/// [`BuildError::InvalidSourcePath`], [`BuildError::EmptyTargetSources`],
/// [`BuildError::MissingLanguageStandard`], [`BuildError::MissingCCompiler`],
/// [`BuildError::MissingCxxCompiler`]).
pub fn plan(req: &PlanRequest<'_>) -> Result<BuildGraph, BuildError> {
    plan_for(req, None)
}

/// Plan only the header imports of sources kept by the check rewrite.
/// Returns `None` for a selected package index outside the graph.
///
/// # Errors
/// The planning errors of [`plan`] for the requested check.
pub fn plan_check(req: &PlanRequest<'_>) -> Result<Option<BuildGraph>, BuildError> {
    let packages = req.selected_packages.unwrap_or(&req.graph.primary_packages);
    let graph = plan_for(req, Some(packages))?;
    let profile_dir = crate::layout::profile_dir(&req.build_dir, &req.profile.name);
    Ok(crate::check::check_selected(
        graph,
        &req.graph.packages,
        packages,
        |pkg| &pkg.package.name,
        |name| crate::layout::package_dir(&profile_dir, false, name),
    ))
}

#[tracing::instrument(name = "plan", level = "info", skip_all, fields(actions = tracing::field::Empty))]
fn plan_for(req: &PlanRequest<'_>, checking: Option<&[usize]>) -> Result<BuildGraph, BuildError> {
    let selected = select_targets(req)?;
    let resolved = resolve_dependencies(&selected, req)?;
    shadowing::reject_standard_header_shadowing(
        &resolved.resolved_deps,
        req.graph,
        req.build_script_outputs,
    )?;
    let graph = emit_actions(&selected, resolved, req, checking)?;
    tracing::Span::current().record("actions", graph.actions.len());
    Ok(graph)
}

/// The packages [`plan`] plans a target of for `req`, by `graph.packages`
/// index: those of its selection and of every target one depends on.
/// It asks nothing of a target's sources, so it answers while a build
/// script is yet to generate them.
///
/// # Errors
/// The selection and dependency-resolution errors of [`plan`].
pub fn planned_packages(req: &PlanRequest<'_>) -> Result<BTreeSet<usize>, BuildError> {
    let selected = select_targets(req)?;
    let resolved = resolve_dependencies(&selected, req)?;
    Ok(resolved.packages)
}

/// What a plan made without running build scripts takes in place of
/// their reports ([`PlanRequest::build_script_outputs`]): each library
/// with no source for `platform`, in a package of `scripted` (those
/// with a build script, by `graph.packages` index), is one its script
/// supplies ([`BuildScriptOutput::external`]).  Such a plan lacks
/// whatever else the scripts would report.
#[must_use]
pub fn libraries_left_to_build_scripts(
    graph: &PackageGraph,
    scripted: &BTreeSet<usize>,
    platform: &cabin_core::TargetPlatform,
) -> HashMap<(usize, String), BuildScriptOutput> {
    let mut supplied = HashMap::new();
    for &idx in scripted {
        for target in &graph.packages[idx].package.targets {
            if target.kind == TargetKind::Library && target.sources_for(platform).next().is_none() {
                supplied.insert(
                    (idx, target.name.to_string()),
                    BuildScriptOutput {
                        external: true,
                        ..Default::default()
                    },
                );
            }
        }
    }
    supplied
}

/// Phase one: resolve the requested selection (or enumerate the
/// default-buildable set) into concrete target IDs, hard-erroring on
/// missing required features for explicitly named targets.
fn select_targets(req: &PlanRequest<'_>) -> Result<Vec<TargetId>, BuildError> {
    let empty_features = BTreeSet::new();
    let enabled_of = |pkg_idx: usize| -> &BTreeSet<String> {
        req.enabled_features
            .and_then(|m| m.get(&pkg_idx))
            .unwrap_or(&empty_features)
    };

    let scripts = req
        .build_scripts
        .iter()
        .map(|script| (script.package, script.name().to_owned()));
    if let Some(sel) = &req.selected {
        let mut selected = resolve_selection(sel, req.graph, req.selected_packages)?;
        // Explicitly named targets hard-error when their
        // `required-features` are not enabled - a silent skip here
        // would turn a typo'd feature selection into "built
        // nothing".
        for tid in &selected {
            let target = lookup_target(tid, req.graph)?;
            let missing = target.missing_required_features(enabled_of(tid.0));
            if !missing.is_empty() {
                return Err(BuildError::TargetRequiresFeatures {
                    target: format_target_id(tid, req.graph),
                    package: req.graph.packages[tid.0].package.name.as_str().to_owned(),
                    missing,
                });
            }
        }
        selected.extend(scripts);
        Ok(selected)
    } else {
        let (mut chosen, gated) =
            default_selection(req.graph, req.selected_packages, req.enabled_features);
        // A script that links nothing leaves a build-context plan no
        // target to select.
        if chosen.is_empty() && (req.build_scripts.is_empty() || !gated.is_empty()) {
            if gated.is_empty() {
                return Err(BuildError::EmptySelectedPackages);
            }
            return Err(BuildError::AllDefaultTargetsRequireFeatures {
                build_context: req.build_context,
                gated: gated
                    .into_iter()
                    .map(|(tid, missing)| (format_target_id(&tid, req.graph), missing))
                    .collect(),
            });
        }
        chosen.extend(scripts);
        Ok(chosen)
    }
}

/// Everything dependency resolution hands the emission phase.
struct ResolvedTargets {
    resolved_deps: HashMap<TargetId, Vec<TargetDepEdge>>,
    packages: BTreeSet<usize>,
    package_names: HashSet<String>,
    topo: Vec<TargetId>,
    standard_compat_violations: Vec<crate::standard_compat::StandardCompatViolation>,
}

/// Phase two: walk the target dep graph from the selection, resolving
/// each raw `deps` entry to a concrete [`TargetDepEdge`], then
/// topo-sort the reachable targets and run the post-resolution
/// standard-compatibility check over the resolved edges.
fn resolve_dependencies(
    selected: &[TargetId],
    req: &PlanRequest<'_>,
) -> Result<ResolvedTargets, BuildError> {
    let empty_features = BTreeSet::new();
    let enabled_of = |pkg_idx: usize| -> &BTreeSet<String> {
        req.enabled_features
            .and_then(|m| m.get(&pkg_idx))
            .unwrap_or(&empty_features)
    };
    let mut resolved_deps: HashMap<TargetId, Vec<TargetDepEdge>> = HashMap::new();
    let mut reachable: HashSet<TargetId> = HashSet::new();
    let mut to_visit: Vec<TargetId> = selected.to_vec();

    while let Some(tid) = to_visit.pop() {
        if !reachable.insert(tid.clone()) {
            continue;
        }
        if let Some(script) = script_of(req, &tid) {
            let edges: Vec<TargetDepEdge> = script
                .libraries
                .iter()
                .map(|library| TargetDepEdge {
                    to: library.clone(),
                    public: false,
                })
                .collect();
            to_visit.extend(edges.iter().map(|edge| edge.to.clone()));
            resolved_deps.insert(tid, edges);
            continue;
        }
        let target = lookup_target(&tid, req.graph)?;
        let mut resolved = Vec::with_capacity(target.deps.len());
        // Dev-only target kinds (`test` / `example`) may reference
        // the owning package's activated `[dev-dependencies]`
        // edges; every other kind resolves through Normal edges
        // only.
        let dev_deps_visible = target.kind.is_dev_only();
        for decl in &target.deps {
            let edge = resolve_target_dep_edge(decl, &tid, dev_deps_visible, req)?;
            let dep = edge.to.clone();
            // A dep edge is an explicit request: a feature-gated
            // dep target whose required features are not enabled
            // on its package is a hard error, not a skip.
            let dep_target = lookup_target(&dep, req.graph)?;
            let missing = dep_target.missing_required_features(enabled_of(dep.0));
            if !missing.is_empty() {
                // CLI feature selection applies to the selected
                // roots only, so the actionable fix depends on how
                // the gated package entered the graph.  For a
                // cross-package reference, mirror
                // `resolve_target_dep`'s edge preference: a Normal
                // edge wins, so the help only points at
                // `[dev-dependencies]` when the dep is reachable
                // through an activated dev edge alone.
                let gated_pkg_is_root = match req.selected_packages {
                    Some(s) => s.contains(&dep.0),
                    None => req.graph.primary_packages.contains(&dep.0),
                };
                let fix = if gated_pkg_is_root {
                    crate::error::FeatureGateFix::RootSelection
                } else if dep.0 == tid.0 {
                    crate::error::FeatureGateFix::UpstreamEdge
                } else if req
                    .active_edges(tid.0, cabin_core::DependencyKind::Normal)
                    .any(|edge| edge.index == dep.0)
                {
                    crate::error::FeatureGateFix::DependencyEdge
                } else {
                    crate::error::FeatureGateFix::DevDependencyEdge
                };
                return Err(BuildError::TargetDepRequiresFeatures {
                    consumer: format_target_id(&tid, req.graph),
                    dep_target: format_target_id(&dep, req.graph),
                    dep_package: req.graph.packages[dep.0].package.name.as_str().to_owned(),
                    missing,
                    fix,
                });
            }
            to_visit.push(dep);
            resolved.push(edge);
        }
        resolved_deps.insert(tid, resolved);
    }

    // Package order makes the reported pair deterministic even with
    // several collisions and multiple reachable targets per package.
    let packages: BTreeSet<usize> = reachable.iter().map(|tid| tid.0).collect();
    let names: Vec<_> = packages
        .iter()
        .map(|&idx| &req.graph.packages[idx].package.name)
        .collect();
    let package_names = scopes::checked_names(&names).map_err(|(package, scoped)| {
        BuildError::PackageNameCollidesWithScope { package, scoped }
    })?;

    let topo = topo_sort_targets(&reachable, &resolved_deps, req.graph)?;

    // Post-resolution standard-compatibility check (D13 over
    // every resolved edge).
    let standard_compat_violations = if req.standard_compat {
        let mut targets = std::borrow::Cow::Borrowed(topo.as_slice());
        if !req.build_scripts.is_empty() {
            targets.to_mut().retain(|tid| script_of(req, tid).is_none());
        }
        crate::standard_compat::edge_violations(&targets, &resolved_deps, req)?
    } else {
        Vec::new()
    };

    Ok(ResolvedTargets {
        resolved_deps,
        packages,
        package_names,
        topo,
        standard_compat_violations,
    })
}

/// Phase three: lower every reachable target in topological order
/// into compile / assemble / archive / link actions and assemble the
/// [`BuildGraph`].
fn emit_actions(
    selected: &[TargetId],
    resolved: ResolvedTargets,
    req: &PlanRequest<'_>,
    checking: Option<&[usize]>,
) -> Result<BuildGraph, BuildError> {
    let ResolvedTargets {
        resolved_deps,
        packages: _,
        package_names,
        topo,
        standard_compat_violations,
    } = resolved;

    // Ninja runs every command from the profile directory, which
    // prefixes every object, archive, and executable path in the IR,
    // so a non-UTF-8 build directory is rejected here instead of
    // lossily converted.
    let profile_dir = crate::layout::profile_dir(&req.build_dir, &req.profile.name);
    let profile_dir = promote_dir(&profile_dir)?;

    let mut actions: Vec<BuildAction> = Vec::new();
    let mut compile_commands: Vec<CompileCommand> = Vec::new();
    let mut standard_violations: Vec<StandardViolation> = Vec::new();
    let mut pch_notes: Vec<crate::PchNote> = Vec::new();
    // The file a dependent's link takes for each target, which for a
    // Windows shared library is its import library.
    let mut output_for_target: HashMap<TargetId, Utf8PathBuf> = HashMap::new();
    let mut std_providers = Vec::new();
    let module_format = req.modules.as_ref().ok().map(|support| support.format);
    let uses_std = topo
        .iter()
        .any(|tid| lookup_target(tid, req.graph).is_ok_and(|target| target.language.import_std));
    // Tool discovery and the working directory are fixed for this plan,
    // so each distinct C++ command needs one probe.
    let mut std_modules: HashMap<Vec<String>, cabin_driver::std_module::StdModule> = HashMap::new();
    let mut runtimes: HashMap<Vec<String>, bool> = HashMap::new();
    // Each static library with a C++ command behind its objects.
    let mut library_commands: Vec<(Utf8PathBuf, Vec<String>)> = Vec::new();
    let mut compatible_runtime = |needed: &[std_module::Request],
                                  own: &[Vec<String>],
                                  libraries: &[(Utf8PathBuf, Vec<String>)],
                                  libs: &[Utf8PathBuf]| {
        needed.is_empty()
            || module_format.is_some_and(|format| {
                own.iter()
                    .chain(std_module::library_commands(libraries, libs))
                    .all(|command| {
                        *runtimes
                            .entry(command.clone())
                            .or_insert_with_key(|argv| (req.std_runtime)(format, argv, profile_dir))
                    })
            })
    };
    let mut shared_libraries: HashMap<TargetId, Vec<Utf8PathBuf>> = HashMap::new();
    let mut plugins: HashMap<TargetId, Vec<(String, Utf8PathBuf)>> = HashMap::new();
    // Per-target source-language manifest, including transitive
    // contributions through `target.deps`; picks each executable's
    // link driver.
    let mut target_languages: HashMap<TargetId, BTreeSet<SourceLanguage>> = HashMap::new();
    // The table of its modules each target that declares any has its
    // collation write, for its dependents' collations.
    let mut module_tables: HashMap<TargetId, crate::ModuleExport> = HashMap::new();
    // Where the compiler searches with the settings of each header-unit
    // directory.
    let mut include_dirs_of: HashMap<Utf8PathBuf, Vec<Utf8PathBuf>> = HashMap::new();

    let windows = req.platform.os == "windows";
    // An object linked into a shared library or a plugin must be
    // position-independent, a static library's included.  Windows code
    // always is, and its compilers take no flag for it.
    let loaded = |tid: &&TargetId| kind_of(req, tid).is_some_and(TargetKind::is_loaded);
    let shared = || topo.iter().filter(loaded);
    let pic: HashSet<&TargetId> = if req.dialect == Dialect::GnuLike && !windows {
        shared()
            .flat_map(|tid| std::iter::once(tid).chain(link_closure(tid, &resolved_deps, req)))
            .collect()
    } else {
        HashSet::new()
    };
    // A program and the DLLs it loads must share one C runtime, or
    // memory one allocates cannot be freed by another.  `cl` links the
    // static runtime by default, a copy per DLL, so a plan that builds
    // a shared library or a plugin compiles everything against the DLL
    // runtime.
    let dynamic_runtime = req.dialect == Dialect::Msvc && shared().next().is_some();
    // shortcut: a build script and its tools start from a fixed
    // environment, read only what the sandbox grants, and are cached by
    // their own bytes; give all three the shared libraries when a
    // build-machine tool needs one.
    if req.build_context
        && let Some(tid) = shared().next()
    {
        return Err(BuildError::SharedLibraryOnBuildMachine {
            target: format_target_id(tid, req.graph),
        });
    }

    for tid in &topo {
        let script = script_of(req, tid);
        let script_target;
        let target = if let Some(script) = script {
            script_target = executable_of(script);
            &script_target
        } else {
            lookup_target(tid, req.graph)?
        };
        let reported = req.build_script_outputs.get(tid);

        let pkg = &req.graph.packages[tid.0];
        let package_dir = promote_dir(&crate::layout::package_dir(
            profile_dir.as_std_path(),
            req.build_context,
            &pkg.package.name,
        ))?
        .to_owned();
        let script_dir = package_dir.join(crate::layout::BUILD_SCRIPT_DIR);
        let pkg_build_dir = match script {
            Some(script) => script_dir.join(script.dir()),
            None => package_dir,
        };
        // The manifest directory is an OS-canonicalized path; promote
        // it to UTF-8 (rejecting non-UTF-8) so the source and include
        // paths it anchors enter the IR as `Utf8PathBuf`.
        let manifest_dir = promote_dir(&pkg.manifest_dir)?;

        // The languages of the objects a link reaching this target
        // through its dependencies takes in: every direct target dep's
        // entry in `target_languages`.  The topo iteration guarantees
        // dependencies are populated before we visit the dependent.
        let languages_through = |public_only: bool| -> BTreeSet<SourceLanguage> {
            resolved_deps
                .get(tid)
                .into_iter()
                .flatten()
                .filter(|edge| edge.public || !public_only)
                .filter_map(|edge| target_languages.get(&edge.to))
                .flatten()
                .copied()
                .collect()
        };
        let linked_through = languages_through(false);

        // Header-only libraries declare include dirs but no
        // translation units.  Skip every action - `collect_link_libs`
        // and `collect_interface` already walk dep targets by their
        // declared interfaces, so consumers still pick up the
        // headers and link the archives behind them, whose languages
        // the manifest passes on.
        if target.kind.is_header_only() {
            target_languages.insert(tid.clone(), linked_through);
            continue;
        }
        // A library a build script supplies was compiled elsewhere, from
        // what the manifest's sources stand for: a link taking it needs
        // the C++ runtime when one of them is C++.  C adds nothing, and
        // nothing here was compiled with `cc`.
        if reported.is_some_and(|reported| reported.external) {
            let mut linked = linked_through;
            let mut sources = target.sources_for(&req.platform);
            if sources.any(|source| classify_source(source) == Some(SourceLanguage::Cxx)) {
                linked.insert(SourceLanguage::Cxx);
            }
            target_languages.insert(tid.clone(), linked);
            continue;
        }

        // Another target may compile the same path with different flags.
        // A placement can only refer to an action of this target.
        let first_action = actions.len();
        let mut prepared: Vec<PreparedSource> = Vec::new();
        let mut assembly: Vec<PreparedAssembly> = Vec::new();
        let out_dir = script_dir.join(crate::layout::BUILD_SCRIPT_OUT_DIR);
        let sources = sources::target_sources(
            &target.sources,
            &target.conditional_sources,
            &req.platform,
            reported,
        );
        for (index, (source, generated)) in sources.enumerate() {
            // A generated source's object stays clear of a declared
            // source's of the same relative path.
            let (objects, sources) = if generated {
                (&script_dir, out_dir.as_path())
            } else {
                (&pkg_build_dir, manifest_dir)
            };
            let Some(kind) = classify(source) else {
                return Err(BuildError::UnrecognizedSourceExtension {
                    target: format_target_id(tid, req.graph),
                    path: source.clone(),
                });
            };
            let object = object_path(objects, target.name.as_str(), source, req.dialect).map_err(
                |reason| BuildError::InvalidSourcePath {
                    target: format_target_id(tid, req.graph),
                    path: source.clone(),
                    reason,
                },
            )?;
            let abs_source = sources.join(source);
            match kind {
                SourceKind::Compile {
                    language,
                    importable,
                } => {
                    let instruction_sets = sources::instruction_sets(
                        &req.platform,
                        req.dialect,
                        &req.clang_cl,
                        language,
                        generated,
                        target.instruction_sets.get(source),
                    );
                    prepared.push(PreparedSource {
                        abs_source,
                        object,
                        language,
                        importable,
                        instruction_sets,
                        header_units: header_units::direct(
                            generated,
                            target.header_units.get(source.as_str()),
                        )
                        .to_vec(),
                        pch_excluded: !generated && target.pch.exclude.contains(source),
                        index,
                    });
                }
                SourceKind::Assemble(syntax) => assembly.push(PreparedAssembly {
                    abs_source,
                    object,
                    syntax,
                    index,
                }),
            }
        }
        // Where each source's object is made and taken in, for the
        // check that ends this target.
        let mut places = vec![Place::Missing; prepared.len() + assembly.len()];
        if prepared.is_empty() && assembly.is_empty() {
            return Err(BuildError::EmptyTargetSources(format_target_id(
                tid, req.graph,
            )));
        }

        // A C/C++ compile when the target has one: the `cabin check`
        // rewrite keeps a definition conflict only with that compile,
        // and of a dependency it keeps the compiles of module sources.
        let module = sources::first_module(&prepared);
        let object = module
            .or(prepared.first())
            .map_or_else(|| &assembly[0].object, |source| &source.object);
        let first_violation = standard_violations.len();
        let collected = collect_interface(
            tid,
            &target.include_dirs,
            &resolved_deps,
            req,
            object,
            &mut standard_violations,
        )?;
        let pkg_standards = if script.is_some() {
            script_standards(&collected.visible, req)?
        } else {
            req.language_standards
                .get(&tid.0)
                .copied()
                .unwrap_or_default()
        };
        enforce_interface_standards(
            tid,
            target,
            &prepared,
            &collected.visible,
            pkg_standards,
            req,
            &mut standard_violations,
        )?;

        // Per-package resolved build flags from the manifest's
        // `[profile]`, `[target.'cfg(...)'.profile]`, and the active
        // `[profile.<name>]` table, plus any `CPPFLAGS` / `CFLAGS` /
        // `CXXFLAGS` / `LDFLAGS` layers the CLI applies.
        let pkg_flags = match script {
            Some(script) => Some(&script.flags),
            None => req.build_flags.get(&tid.0),
        };

        // Compose include_dirs and defines: existing target +
        // per-package build flags, partitioned into the user (`-I`)
        // and system (`-isystem` / `/external:I`) buckets.
        let mut include_dirs = collected.user;
        let mut system_include_dirs = collected.system;
        if let Some(flags) = pkg_flags {
            for inc in &flags.include_dirs {
                let absolute = if inc.is_absolute() {
                    inc.clone()
                } else {
                    manifest_dir.join(inc)
                };
                if !include_dirs.contains(&absolute) && !system_include_dirs.contains(&absolute) {
                    include_dirs.push(absolute);
                }
            }
        }
        // An MSVC toolchain that predates `/external:I` cannot spell
        // the system bucket; fall back to plain `/I` for those dirs.
        if req.dialect == Dialect::Msvc && !req.msvc_external_includes {
            for dir in system_include_dirs.drain(..) {
                if !include_dirs.contains(&dir) {
                    include_dirs.push(dir);
                }
            }
        }
        // A target's own definition overrides the package's definition
        // of the same macro, as a target's setting overrides its package's.
        let mut defines: Vec<String> = target.defines.clone();
        defines.extend(reported.into_iter().flat_map(|r| r.defines.iter().cloned()));
        if let Some(flags) = pkg_flags {
            let target_own: HashSet<&str> = defines.iter().map(|d| macro_name(d)).collect();
            let package: Vec<String> = flags
                .defines
                .iter()
                .filter(|d| !target_own.contains(macro_name(d)))
                .cloned()
                .collect();
            defines.extend(package);
        }
        // The target's own definitions override an incoming interface
        // definition of the same macro.
        let own: HashSet<&str> = defines.iter().map(|d| macro_name(d)).collect();
        let incoming: Vec<String> = collected
            .defines
            .into_iter()
            .filter(|d| !own.contains(macro_name(d)))
            .collect();
        defines.extend(incoming);
        let extra_compile_args: &[String] =
            pkg_flags.map_or(&[], |f| f.extra_compile_args.as_slice());
        let cflags: &[String] = pkg_flags.map_or(&[], |f| f.cflags.as_slice());
        let cxxflags: &[String] = pkg_flags.map_or(&[], |f| f.cxxflags.as_slice());
        let ldflags: &[String] = pkg_flags.map_or(&[], |f| f.ldflags.as_slice());

        // Strictly per-target: two targets in one build may differ in
        // both level and `gnu-extensions`.  `true` stays requested on
        // the MSVC dialect, where the check below refuses it.
        let gnu_extensions = match cabin_core::effective_gnu_extensions(
            &req.graph.packages[tid.0].package.language,
            target,
        ) {
            cabin_core::GnuExtensions::Off => false,
            cabin_core::GnuExtensions::On => true,
            cabin_core::GnuExtensions::IfAvailable => req.dialect == Dialect::GnuLike,
        };
        let mut module_dependencies: Vec<(Utf8PathBuf, bool)> =
            dependencies_of(tid, &resolved_deps, req)
                .into_iter()
                .filter_map(|dep| {
                    let visible = collected.visible.contains(dep);
                    Some((module_tables.get(dep)?.table.clone(), visible))
                })
                .collect();
        // `+` is outside the target-name grammar, so no object
        // directory has these names.
        let collated = |file: &str| {
            pkg_build_dir
                .join(crate::layout::OBJECT_DIR)
                .join(format!("{}+{file}", target.name))
        };
        let unsupported = |reason: &str| BuildError::ModulesUnsupported {
            target: format_target_id(tid, req.graph),
            reason: reason.to_owned(),
        };
        let support = || req.modules.as_ref().map_err(|e| unsupported(e));
        let mut std_object: Option<std_module::Objects> = None;
        let mut commands: Vec<Vec<String>> = Vec::new();
        let mut units: Vec<CollateUnit> = Vec::new();
        let mut objects: Vec<Utf8PathBuf> = Vec::with_capacity(prepared.len());
        // Each set of compile flags the target's compiles of a language
        // share, with the header precompiled for it.
        let mut precompiled: Vec<(CompileAction, Box<PrecompiledHeader>)> = Vec::new();
        for ps in &prepared {
            let depfile = depfile_path(&ps.object);
            let dispatch = compile_dispatch(ps.language, req.toolchain)
                .map_err(|err| err.attach_target_path(tid, req.graph, &ps.abs_source))?;
            // Escape-hatch flags: the language-neutral list first, then
            // the language-specific one - so a per-language override
            // always appears later in argv, where the compiler treats
            // it as the final word.
            let extra_language_compile_args = match ps.language {
                SourceLanguage::C => cflags,
                SourceLanguage::Cxx => cxxflags,
            };
            let mut extra_flags =
                Vec::with_capacity(extra_compile_args.len() + extra_language_compile_args.len());
            extra_flags.extend(extra_compile_args.iter().cloned());
            extra_flags.extend(extra_language_compile_args.iter().cloned());
            let compiler_wrapper = req.compiler_wrapper.map(|wrapper| wrapper.path.clone());
            // Manifest loading rejects targets whose listed sources
            // compile a language without an effective standard, so a
            // `None` here is a source a build script generated, or a
            // package that bypassed the parser - reject it with the
            // same actionable message.
            let missing_standard = |field: &'static str| BuildError::MissingLanguageStandard {
                target: format_target_id(tid, req.graph),
                language: ps.language.human_label(),
                field,
            };
            let standard = match ps.language {
                SourceLanguage::C => LanguageStandard::C(
                    cabin_core::effective_c(&pkg_standards, target)
                        .ok_or_else(|| missing_standard("c-standard"))?
                        .standard,
                ),
                SourceLanguage::Cxx => LanguageStandard::Cxx(
                    cabin_core::effective_cxx(&pkg_standards, target)
                        .ok_or_else(|| missing_standard("cxx-standard"))?
                        .standard,
                ),
            };
            // A different standard cannot make this driver compile Objective-C.
            // Report the language first if the compile survives check pruning.
            let unsupported_objc = sources::unsupported_objective_c(&ps.abs_source, req.dialect);
            if unsupported_objc {
                standard_violations.push(StandardViolation {
                    object: ps.object.clone(),
                    error: PlannedStandardError::ObjectiveCUnsupported {
                        target: format_target_id(tid, req.graph),
                        path: ps.abs_source.clone(),
                    },
                });
            }
            // An MSVC-dialect compile whose standard has no stable
            // `/std:` flag cannot be lowered.  Record the violation
            // instead of failing eagerly: the `cabin check` rewrite
            // prunes dependency compiles after planning, and a
            // pruned compile must not gate the command.  The CLI
            // surfaces surviving violations through
            // `validate_planned_standards` before anything is
            // written.
            let msvc_spelling_missing =
                req.dialect == Dialect::Msvc && standard.msvc_spelling().is_none();
            if msvc_spelling_missing {
                standard_violations.push(StandardViolation {
                    object: ps.object.clone(),
                    error: PlannedStandardError::StandardUnsupportedOnMsvcDialect {
                        target: format_target_id(tid, req.graph),
                        language: ps.language.human_label(),
                        standard: standard.as_str(),
                    },
                });
            }
            // `cl.exe` has no GNU dialect mode, so `gnu-extensions`
            // cannot be honored - and must never be silently
            // ignored.  Recorded (not failed eagerly) for the same
            // check-rewrite reason as the missing-spelling case.
            let msvc_gnu_extensions = req.dialect == Dialect::Msvc && gnu_extensions;
            if msvc_gnu_extensions {
                standard_violations.push(StandardViolation {
                    object: ps.object.clone(),
                    error: PlannedStandardError::GnuExtensionsUnsupportedOnMsvcDialect {
                        target: format_target_id(tid, req.graph),
                    },
                });
            }
            // Escape-hatch conflicts: a candidate covers this
            // compile when its language matches and its scope is the
            // whole package or this specific target.
            if script.is_none()
                && let Some(candidates) = req.standard_flag_conflicts.get(&tid.0)
            {
                for candidate in candidates {
                    let covers = candidate.language == ps.language
                        && candidate
                            .target
                            .as_deref()
                            .is_none_or(|t| t == tid.1.as_str());
                    if covers {
                        standard_violations.push(StandardViolation {
                            object: ps.object.clone(),
                            error: PlannedStandardError::StandardFlagConflict(Box::new(
                                candidate.clone(),
                            )),
                        });
                    }
                }
            }
            let mut compile = CompileAction {
                standard,
                gnu_extensions,
                source: ps.abs_source.clone(),
                object: ps.object.clone(),
                mode: CompileMode::Object,
                depfile: Some(depfile),
                clang_depfile: false,
                module_response: None,
                clang_cl: req.clang_cl.contains(&ps.language),
                compiler: dispatch.driver.clone(),
                target: req.clang_target.clone(),
                sysroot: req.sysroot.clone(),
                compiler_wrapper,
                arguments: CompileArguments {
                    opt_level: req.profile.opt_level,
                    debug_info: req.profile.debug,
                    define_ndebug: !req.profile.assertions,
                    include_dirs: include_dirs.clone(),
                    system_include_dirs: system_include_dirs.clone(),
                    defines: defines.clone(),
                    instruction_sets: ps.instruction_sets.clone(),
                    fp_contract: target.fp_contract,
                    float_store: sources::float_store(
                        target.float_store,
                        &req.platform,
                        &req.gcc,
                        ps.language,
                    ),
                    pic: pic.contains(tid),
                    dynamic_runtime,
                    zc_cplusplus: req.zc_cplusplus,
                    enable_cxx_modules: false,
                    provider_flags: collected.args.clone(),
                    extra_flags,
                },
                modules: None,
                header_units: Vec::new(),
                header_map: None,
                pch: None,
                description: format!("{} {}", dispatch.description_tag, ps.object),
            };
            if uses_std && ps.language == SourceLanguage::Cxx {
                if std_module::request(target.language.import_std, standard, std_object.is_some())
                    .map_err(unsupported)?
                {
                    std_module::validate(&standard_violations[first_violation..], &ps.object)?;
                    let support = req.modules.as_ref().map_err(|reason| {
                        unsupported(&format!(
                            "{reason}. `import-std` needs GCC 15 or later, MSVC of Visual Studio \
                             2022 17.8 or later, or LLVM Clang 18.1.2 or later (not Apple Clang) \
                             with matching libc++ and `clang-scan-deps` installed beside the compiler",
                        ))
                    })?;
                    let shared = cabin_driver::std_module::settings(
                        req.dialect,
                        compile.clone(),
                        req.dialect == Dialect::GnuLike && !windows,
                    );
                    let command = cabin_driver::lower::probe_argv(req.dialect, &shared)
                        .ok_or_else(|| unsupported("the compiler has no flag for this C++ mode"))?;
                    let provider = if let Some(known) = std_modules.get(&command) {
                        known.clone()
                    } else {
                        let found = (req.std_module)(support.format, &shared, profile_dir)
                            .map_err(|e| unsupported(&e))?;
                        std_modules.insert(command, found.clone());
                        found
                    };
                    let compile_as = |module: &str, source: Utf8PathBuf| {
                        let object = crate::layout::std_module_object(
                            profile_dir,
                            req.build_context,
                            req.dialect,
                            &provider.identity,
                            module,
                        );
                        let depfile = depfile_path(&object);
                        cabin_driver::std_module::compile(
                            source,
                            &provider.system_include_dirs,
                            shared.clone(),
                            object,
                            depfile,
                        )
                    };
                    let std = compile_as("std", provider.source.clone());
                    let compat = compile_as("std.compat", provider.compat_source.clone());
                    std_object = Some(std_module::Objects {
                        std: std.object.clone(),
                        compat: compat.object.clone(),
                    });
                    std_module::attach(
                        &mut actions,
                        &mut module_dependencies,
                        support,
                        std,
                        compat,
                        cabin_driver::lower::module_standard(standard, gnu_extensions),
                    )
                    .map_err(|path| BuildError::ModuleMapPath { path })?;
                }
                if let Some(command) = cabin_driver::lower::probe_argv(req.dialect, &compile)
                    && !commands.contains(&command)
                {
                    commands.push(command);
                }
            }
            let importable = ps.importable;
            let Some(modular) = sources::needs_scan(standard, ps, module, &module_dependencies)
            else {
                return Err(BuildError::ModuleNeedsCxx20 {
                    target: format_target_id(tid, req.graph),
                    path: ps.abs_source.clone(),
                    standard: standard.as_str(),
                });
            };
            let skip_units = header_units::skipped(checking, tid.0, &ps.header_units);
            let header_compiler = if skip_units {
                None
            } else {
                header_units::request(standard, req.cxx_identity, &ps.header_units).map_err(
                    |reason| BuildError::HeaderUnitsUnsupported {
                        target: format_target_id(tid, req.graph),
                        path: ps.abs_source.clone(),
                        reason,
                    },
                )?
            };
            if let (Some(header), Some(formats)) = (target.pch.header(ps.language), &req.pch)
                && !ps.pch_excluded
            {
                let format = formats
                    .iter()
                    .find(|(language, _)| *language == ps.language)
                    .map(|(_, format)| *format);
                let unread = sources::objective_c_pch_reason(&ps.abs_source).or(match format {
                    None => Some("Cabin does not know how its compiler precompiles a header"),
                    Some(PchFormat::Gcc) if modular => {
                        Some("GCC reads no precompiled header in a compile that uses C++ modules")
                    }
                    // Nothing comes ahead of a module's declaration.
                    Some(_) if importable => Some("it is a C++ module interface"),
                    Some(_) => None,
                });
                if let (None, Some(format)) = (unread, format) {
                    // A forced include would land ahead of the header in
                    // the precompile and after it everywhere else.
                    // `--include-directory` and its kin name include paths.
                    let refused = |flag: &str| match req.dialect {
                        Dialect::GnuLike => {
                            ["-include", "-imacros"].iter().any(|p| flag.starts_with(p))
                                || ["--include", "--imacros"].iter().any(|p| {
                                    flag.strip_prefix(p).is_some_and(|rest| {
                                        rest.is_empty() || rest.starts_with('=')
                                    })
                                })
                        }
                        Dialect::Msvc => ["/FI", "/Yc", "/Yu", "/Fp", "-FI", "-Yc", "-Yu", "-Fp"]
                            .iter()
                            .any(|p| flag.starts_with(p)),
                    };
                    let arguments = &compile.arguments;
                    let mut flags = arguments
                        .provider_flags
                        .iter()
                        .chain(&arguments.extra_flags);
                    if let Some(flag) = flags.find(|f| refused(f)) {
                        return Err(BuildError::PchFlagConflict {
                            target: format_target_id(tid, req.graph),
                            flag: flag.clone(),
                        });
                    }
                    // What GCC preprocesses names the `.gch` and holds
                    // none of it, so a cache that keys a compile on that
                    // text would reuse an object compiled against a
                    // header that has since changed.  ccache reads the
                    // file named there.
                    let ccache = req
                        .compiler_wrapper
                        .is_some_and(|wrapper| wrapper.kind.as_key() == "ccache");
                    if format == PchFormat::Gcc && !ccache {
                        compile.compiler_wrapper = None;
                    }
                    let key = CompileAction {
                        source: Utf8PathBuf::new(),
                        object: Utf8PathBuf::new(),
                        depfile: None,
                        description: String::new(),
                        ..compile.clone()
                    };
                    let found = precompiled.iter().find(|(flags, _)| *flags == key);
                    let pch = if let Some((_, pch)) = found {
                        pch.clone()
                    } else {
                        let tag = match ps.language {
                            SourceLanguage::C => "c-pch",
                            SourceLanguage::Cxx => "cxx-pch",
                        };
                        let dir = match precompiled
                            .iter()
                            .filter(|(flags, _)| flags.standard.language() == ps.language)
                            .count()
                        {
                            0 => collated(tag),
                            n => collated(&format!("{tag}-{}", n + 1)),
                        };
                        let (action, pch) =
                            precompile(&key, format, manifest_dir.join(header), &dir, req);
                        // MSVC's precompile writes the object that
                        // carries what the header defines.
                        if format == PchFormat::Msvc {
                            objects.push(action.object.clone());
                        }
                        actions.push(BuildAction::Compile(action));
                        precompiled.push((key, pch.clone()));
                        pch
                    };
                    compile.pch = Some(PchUse::Binary(pch));
                } else if let Some(reason) = unread {
                    pch_notes.push(crate::PchNote {
                        target: format_target_id(tid, req.graph),
                        language: ps.language,
                        header: header.clone(),
                        source: Some(ps.abs_source.clone()),
                        reason,
                    });
                }
            }
            // A standard without a flag has its violation above.
            if let Some(compiler) = header_compiler
                && let Some(command) = cabin_driver::lower::probe_argv(req.dialect, &compile)
            {
                let template = header_units::configuration(compile.clone(), compiler);
                let dir = header_units::directory(
                    &pkg_build_dir,
                    compiler,
                    &command,
                    &template,
                    &pkg.package.targets,
                );
                let (format, name, reason) = match compiler.kind {
                    cabin_core::CompilerKind::Gcc => (
                        ModuleFormat::Gcc,
                        "GCC",
                        "it reads only ASCII characters other than a blank and `?` there; choose a build directory and file names with only those",
                    ),
                    cabin_core::CompilerKind::Msvc => (
                        ModuleFormat::Msvc,
                        "MSVC",
                        "`=` separates a header from its unit; choose a build directory and header path without `=`",
                    ),
                    _ => (
                        ModuleFormat::Clang,
                        "Clang",
                        "`=` separates a module name from its path; choose a build directory and header name without `=`",
                    ),
                };
                if format != ModuleFormat::Clang && !include_dirs_of.contains_key(&dir) {
                    include_dirs_of.insert(dir.clone(), (req.include_dirs)(format, &command));
                }
                let dirs = include_dirs_of.get(&dir).map_or(&[][..], Vec::as_slice);
                let refused = |path| BuildError::HeaderUnitPath {
                    path,
                    compiler: name,
                    reason,
                };
                let inputs = |imports: &[String]| {
                    header_units::inputs(&dir, imports, format).map_err(refused)
                };
                let beside = ps.abs_source.parent().into_iter();
                let plain = &template.arguments.include_dirs;
                let plain: Vec<_> = beside.chain(plain.iter().map(|dir| &**dir)).collect();
                // The file of a header, or the name of a system one that the
                // compiler finds. MSVC does not report the file it found.
                // Verus has no model of the file system. The plan relies on `dirs`
                // being the directories the compiler searches, in order, as
                // `system_header_search_uses_the_compiler_and_tracks_its_result`
                // tests. MSVC refuses an import that it finds elsewhere.
                let locate =
                    |header: &str| match header_units::source(manifest_dir, &out_dir, header) {
                        (Some(root), path) => Ok(root.join(path)),
                        (None, name) if format == ModuleFormat::Msvc => dirs
                            .iter()
                            .map(|dir| dir.join(name))
                            .find(|file| file.is_file())
                            .ok_or_else(|| BuildError::HeaderUnitMissing {
                                header: name.to_owned(),
                                target: format_target_id(tid, req.graph),
                            }),
                        (None, name) => Ok(name.into()),
                    };
                // The rows pair the paths of each of `headers` with its unit.
                // Verus has no model of the files those paths come from, nor
                // checks this planner function. It assumes that the callers
                // pass every header the compile can import, as
                // `maps_give_a_unit_its_own_imports_and_a_source_all_it_reaches`
                // tests. GCC and MSVC refuse a header without a row.
                let map = |output: &Utf8PathBuf, headers: &[&str]| {
                    let mut rows = Vec::new();
                    for header in headers {
                        let unit = header_units::artifact(&dir, header, format);
                        let names = match format {
                            ModuleFormat::Gcc => {
                                let (root, name) =
                                    header_units::source(manifest_dir, &out_dir, header);
                                header_units::gcc_names(root, name, &plain, dirs)
                            }
                            ModuleFormat::Msvc => vec![locate(header)?],
                            _ => return Ok(None),
                        };
                        rows.extend(names.into_iter().map(|name| (name, unit.clone())));
                    }
                    if headers.is_empty() {
                        return Ok(None);
                    }
                    header_units::header_map(output, rows, format)
                        .map(|map| Some(Box::new(map)))
                        .map_err(refused)
                };
                let reach = |imports| {
                    header_units::reachable(&ps.abs_source, imports, &target.header_units)
                };
                let headers = reach(&ps.header_units)?;
                let all = map(&compile.object, &headers)?;
                header_units::consume(&mut compile, inputs(&ps.header_units)?, all, &template);
                for header in headers {
                    let nested = target
                        .header_units
                        .get(header)
                        .map_or(&[][..], Vec::as_slice);
                    let system = header_units::source(manifest_dir, &out_dir, header)
                        .0
                        .is_none();
                    let object = header_units::artifact(&dir, header, format);
                    let mut template = template.clone();
                    // GCC turns an include of a header in the map into an
                    // import, so a unit's map has only what it declares, and
                    // for GCC the unit itself.
                    let mut own = reach(nested)?;
                    if format == ModuleFormat::Gcc {
                        own.push(header);
                    }
                    template.header_map = map(&object, &own)?;
                    let linked = header_units::linked(&object, format, &mut objects);
                    header_units::attach(
                        &mut actions,
                        template,
                        locate(header)?,
                        object,
                        system,
                        linked,
                        inputs(nested)?,
                    )
                    .map_err(|path| BuildError::HeaderUnitConflict { path })?;
                }
            }
            let scan = if modular {
                Some(
                    sources::prepare_scan(
                        &mut compile,
                        &mut units,
                        support()?,
                        importable,
                        collated("modules.dd"),
                    )
                    .map_err(|path| BuildError::ModuleMapPath { path })?,
                )
            } else {
                None
            };
            // A skipped import has no PCM. Don't advertise a command
            // missing its required arguments to editor tools.
            if !unsupported_objc && !skip_units {
                record_command(
                    &mut compile_commands,
                    profile_dir.to_path_buf(),
                    req.dialect,
                    &mut compile,
                );
            }
            // Only after the database entry, which keeps `/showIncludes`:
            // clang-tidy drops that from a database command but not
            // `/clang:-MD`, whose depfile it would write.  A compiler
            // wrapper keeps `/showIncludes` too, which its cache hit
            // replays: a hit need not write the depfile, and Ninja reads
            // a missing depfile as no dependencies.
            compile.clang_depfile = sources::clang_depfile(&compile);
            places[ps.index] = Place::At {
                action: sources::target_actions(&actions, first_action).len(),
                input: objects.len(),
            };
            sources::append_compile(&mut actions, &mut objects, compile, scan);
        }
        if req.pch.is_some() {
            for language in [SourceLanguage::C, SourceLanguage::Cxx] {
                let Some(header) = target.pch.header(language) else {
                    continue;
                };
                if precompiled
                    .iter()
                    .any(|(flags, _)| flags.standard.language() == language)
                {
                    continue;
                }
                let target_name = format_target_id(tid, req.graph);
                let mut sources = prepared.iter().filter(|ps| ps.language == language);
                let reason = if sources.clone().next().is_none() {
                    "the target has no source in that language"
                } else if sources.all(|ps| ps.pch_excluded) {
                    "each of its sources in that language is in `pch-exclude`"
                } else {
                    pch_notes
                        .iter()
                        .find(|note| note.target == target_name && note.language == language)
                        .map_or("no source reads it", |note| note.reason)
                };
                pch_notes.push(crate::PchNote {
                    target: target_name,
                    language,
                    header: header.clone(),
                    source: None,
                    reason,
                });
            }
        }
        // With nothing to scan, a target still collates what two
        // dependencies declare: only that reports a module name both
        // of them declare.
        let mut collation = None;
        let needed = !units.is_empty() || module_dependencies.len() > 1;
        if let (true, Ok(support)) = (needed, &req.modules) {
            collation = Some(actions.len());
            let table = collated("modules.json");
            let dyndep = collated("modules.dd");
            let name = format_target_id(tid, req.graph);
            lowering::record_provider(
                &mut module_tables,
                tid.clone(),
                module,
                crate::ModuleExport {
                    target: name.clone(),
                    table: table.clone(),
                    dyndep: dyndep.clone(),
                    source_root: manifest_dir.to_owned(),
                    generated_root: out_dir.clone(),
                },
            );
            actions.push(BuildAction::Collate(CollateAction {
                format: support.format,
                standard: cabin_core::effective_cxx(&pkg_standards, target).map_or_else(
                    String::new,
                    |effective| {
                        cabin_driver::lower::module_standard(
                            LanguageStandard::Cxx(effective.standard),
                            gnu_extensions,
                        )
                    },
                ),
                dependencies: module_dependencies,
                dyndep,
                table,
                description: format!("MODULES {name}"),
                target: name,
                units,
            }));
        }
        for asm in &assembly {
            // The lead compiler is the one the dialect was detected
            // from, so it is the driver that understands its syntax.
            let Some(assembler) = req
                .dialect
                .assembler(asm.syntax, req.toolchain.lead().path())
            else {
                let (syntax, needs) = match asm.syntax {
                    AssemblySyntax::Gnu => ("GNU", "a GCC or Clang toolchain"),
                    AssemblySyntax::Masm => (
                        "MASM",
                        "MSVC's `cl.exe`, beside which `ml64.exe` is installed",
                    ),
                };
                let violation = standard_violations.len();
                standard_violations.push(StandardViolation {
                    object: asm.object.clone(),
                    error: PlannedStandardError::AssemblyNeedsToolchain {
                        target: format_target_id(tid, req.graph),
                        path: asm.abs_source.clone(),
                        syntax,
                        needs,
                    },
                });
                places[asm.index] = Place::Unassembled { violation };
                continue;
            };
            let action = AssembleAction {
                assembler,
                target: req.clang_target.clone(),
                sysroot: req.sysroot.clone(),
                source: asm.abs_source.clone(),
                object: asm.object.clone(),
                depfile: Some(depfile_path(&asm.object)),
                include_dirs: include_dirs
                    .iter()
                    .chain(&system_include_dirs)
                    .cloned()
                    .collect(),
                defines: defines.clone(),
                pic: pic.contains(tid),
                description: format!("AS {}", asm.object),
            };
            places[asm.index] =
                sources::place_assembly(&mut actions, first_action, &mut objects, action);
        }

        let mut languages_here = linked_through.clone();
        languages_here.extend(prepared.iter().map(|p| p.language));

        let collation = collation.map(|index| &actions[index]);
        match target.kind {
            TargetKind::Library => {
                let lib_path =
                    pkg_build_dir.join(req.dialect.static_library_name(target.name.as_str()));
                let needed = std_module::requests(std_object, &[], &std_providers, collation);
                std_module::archive(&mut std_providers, &lib_path, needed);
                library_commands.extend(commands.into_iter().map(|c| (lib_path.clone(), c)));
                let archive = ArchiveAction {
                    archiver: req.toolchain.ar.path().to_path_buf(),
                    windows_rsp_quoting: req.archiver_windows_rsp_quoting,
                    output: lib_path.clone(),
                    inputs: objects,
                    description: format!("AR {lib_path}"),
                };
                sources::finish_archive(&mut actions, archive);
                output_for_target.insert(tid.clone(), lib_path);
            }
            TargetKind::Executable
            | TargetKind::Test
            | TargetKind::Example
            | TargetKind::SharedLibrary
            | TargetKind::Plugin => {
                let apple = matches!(req.platform.os.as_str(), "macos" | "ios");
                let name = target.name.as_str();
                let plugin = target.kind == TargetKind::Plugin;
                let (exe_path, produces) = if target.kind.is_loaded() {
                    let dir = if plugin {
                        crate::layout::PLUGIN_DIR
                    } else {
                        crate::layout::SHARED_LIBRARY_DIR
                    };
                    let dir = pkg_build_dir.join(dir).join(name);
                    let format = match req.dialect.import_library_name(name, &req.platform) {
                        Some(import_library) => SharedLibraryFormat::Coff {
                            import_library: dir.join(import_library),
                        },
                        None if apple && plugin => SharedLibraryFormat::MachOBundle,
                        None if apple => SharedLibraryFormat::MachO,
                        None => SharedLibraryFormat::Elf,
                    };
                    let file = if plugin {
                        req.dialect.plugin_name(name, &req.platform)
                    } else {
                        req.dialect.shared_library_name(name, &req.platform)
                    };
                    (dir.join(file), LinkOutput::SharedLibrary(format))
                } else {
                    (
                        pkg_build_dir.join(req.dialect.executable_name(name, &req.platform)),
                        LinkOutput::Executable,
                    )
                };
                let lib_paths = collect_link_libs(tid, &resolved_deps, req, &output_for_target);

                // System libraries required by this executable's
                // dependency closure (e.g. a static library
                // dependency's `link-libs`).  Carried as bare names on the LinkAction
                // so the dialect lowering spells them (`-l<name>` for
                // GNU, `<name>.lib` for MSVC) and places them after the
                // archives for left-to-right resolution. `arguments`
                // is the package's own raw `ldflags`, then the link
                // arguments of the system-supplied targets it reaches.
                // Apple's linker resolves archives in any order and
                // warns on a repeated library, so its links name each
                // once; other linkers search left to right.
                let mut link_arguments = ldflags.to_vec();
                link_arguments.extend(collect_system_link_args(
                    tid,
                    &resolved_deps,
                    req,
                    &output_for_target,
                    !apple,
                ));
                let needed =
                    std_module::requests(std_object, &lib_paths, &std_providers, collation);
                let compatible =
                    compatible_runtime(&needed, &commands, &library_commands, &lib_paths);
                let chosen = std_module::link(
                    &mut objects,
                    &needed,
                    module_format,
                    &mut link_arguments,
                    compatible,
                );
                let linked_std = chosen.unwrap_or_else(|reason| {
                    standard_violations.push(StandardViolation {
                        object: exe_path.clone(),
                        error: PlannedStandardError::StdModuleLink {
                            target: format_target_id(tid, req.graph),
                            reason,
                        },
                    });
                    None
                });
                let (link_libs, frameworks) = collect_link_names(
                    tid,
                    script.map(|script| &script.flags),
                    &resolved_deps,
                    req,
                    apple,
                );

                // Link-driver pick: C++ if any of this target's
                // own objects came from a C++ source, or if any
                // transitively reachable object did, or if none came
                // from C either (assembly only).  Otherwise the C
                // compiler drives the link, which keeps pure-C
                // executables off the C++ runtime.
                let languages_slice: Vec<SourceLanguage> = languages_here.iter().copied().collect();
                let driver_language = link_driver_language(&languages_slice);
                let driver_path = match driver_language {
                    // A C++ object was compiled with `cxx`, so the lead is
                    // `cxx`; an assembly-only closure links with either.
                    SourceLanguage::Cxx => req.toolchain.lead().path(),
                    // Only a lowered C source puts C in the manifest, and
                    // `compile_dispatch` fails its compile without `cc`.
                    SourceLanguage::C => req
                        .toolchain
                        .cc
                        .as_ref()
                        .expect("a C object in the link closure was compiled with `cc`")
                        .path(),
                };
                let loaded = loaded_libraries(tid, &resolved_deps, req, &output_for_target)?;
                // Windows has no run path: `shared_libraries` instead.
                let dirs = loaded.iter().filter_map(|file| file.parent());
                let mut dirs: Vec<Utf8PathBuf> = dirs
                    .filter(|_| !windows)
                    .map(camino::Utf8Path::to_owned)
                    .collect();
                // An ELF loader, and a linker that reads the same list,
                // splits it at each `:` and expands `$ORIGIN`, `$LIB`
                // and `$PLATFORM` in it.
                if !apple
                    && let Some(dir) = dirs.iter().find(|dir| dir.as_str().contains([':', '$']))
                {
                    return Err(BuildError::RunPathDirectory { dir: dir.clone() });
                }
                let mut rpath_link = Vec::new();
                if req.export && !dirs.is_empty() {
                    let origin = if apple { "@loader_path" } else { "$ORIGIN" };
                    let lib = if target.kind.produces_shared_library() {
                        origin.to_owned()
                    } else {
                        format!("{origin}/../lib")
                    };
                    // The link still finds in the build what the
                    // installed file finds beside itself.
                    rpath_link = std::mem::replace(&mut dirs, vec![lib.into()]);
                    if apple {
                        rpath_link.clear();
                    }
                }
                let rpath = dirs;
                let script_ran = req
                    .build_script_outputs
                    .contains_key(&(tid.0, script_name(req.build_context).to_owned()));
                let follows = lowering::link_follows_script(ldflags, script.is_some(), script_ran);
                let link = LinkAction {
                    linker: driver_path.to_path_buf(),
                    target: req.clang_target.clone(),
                    sysroot: req.sysroot.clone(),
                    output: exe_path.clone(),
                    produces,
                    rpath,
                    rpath_link,
                    inputs: objects,
                    arguments: link_arguments,
                    link_libs,
                    frameworks,
                    rerun_stamp: follows
                        .then(|| script_dir.join(crate::layout::BUILD_SCRIPT_STAMP)),
                    description: format!("LINK {exe_path}"),
                };
                // A dependent's link takes the import library, and no
                // link takes a plugin.
                let import_library = link.import_library().filter(|_| !plugin);
                let linked_as = import_library.unwrap_or(&exe_path).clone();
                std_module::shared(
                    &mut std_providers,
                    target.kind,
                    module.is_some(),
                    collation,
                    linked_std,
                );
                sources::finish_link(&mut actions, link, lib_paths);
                output_for_target.insert(tid.clone(), linked_as);
                // In the order of `deps`, which the manifest keeps.
                let named = resolved_deps.get(tid).into_iter().flatten();
                let named: Vec<(String, Utf8PathBuf)> = named
                    .filter(|edge| is_plugin(req, &edge.to))
                    .filter_map(|edge| {
                        Some((edge.to.1.clone(), output_for_target.get(&edge.to)?.clone()))
                    })
                    .collect();
                if !named.is_empty() {
                    plugins.insert(tid.clone(), named);
                }
                if !loaded.is_empty() {
                    shared_libraries.insert(tid.clone(), loaded);
                }
            }
            TargetKind::HeaderOnly => {
                unreachable!("header-only targets are skipped before action generation")
            }
        }
        let assembler = req.dialect.assembly_syntax(req.toolchain.lead().path());
        assert_eq!(
            check_manifest_sources(
                (&target.sources, &target.conditional_sources, &req.platform),
                reported,
                (manifest_dir, out_dir.as_path()),
                &places,
                (
                    sources::target_actions(&actions, first_action),
                    &standard_violations,
                ),
                req.toolchain,
                assembler,
            ),
            None,
            "the archive or link of `{}` takes in an object of each of its sources",
            format_target_id(tid, req.graph),
        );
        // A dependent links this target's own objects only when they
        // are archived (`collect_link_libs` keeps libraries).  A shared
        // library is linked whole, its language runtimes with it, and
        // past it the dependent's link follows public edges only.
        let linked = match target.kind {
            TargetKind::Library => languages_here,
            TargetKind::SharedLibrary => languages_through(true),
            // Nothing of a plugin is in a dependent's link.
            TargetKind::Plugin => BTreeSet::new(),
            _ => linked_through,
        };
        target_languages.insert(tid.clone(), linked);
    }

    // First what every compiled interface is written with: Ninja learns
    // which compile writes one only from a compile it was asked for,
    // and a library's archive asks for none of its dependencies'.
    // No compile asks for the collation of a target without scans.
    let interfaces = actions.iter().filter_map(|action| match action {
        BuildAction::Compile(compile) if compile.mode == CompileMode::Object => {
            let modules = compile.modules.as_ref()?;
            modules.interface.is_some().then(|| compile.object.clone())
        }
        BuildAction::Collate(collate) if collate.units.is_empty() => Some(collate.dyndep.clone()),
        _ => None,
    });
    // No link reads a plugin, so a target's plugins are asked for
    // beside it.
    let mut default_outputs: Vec<Utf8PathBuf> = interfaces
        .chain(selected.iter().flat_map(|tid| {
            let own = output_for_target.get(tid);
            let loaded = plugins.get(tid).into_iter().flatten();
            own.into_iter().chain(loaded.map(|(_, file)| file)).cloned()
        }))
        .collect();
    let named = |tid: &TargetId| {
        let package = req.graph.packages[tid.0].package.name.as_str().to_owned();
        (package, tid.1.clone())
    };
    let target_outputs = selected
        .iter()
        .filter_map(|tid| Some((named(tid), output_for_target.get(tid)?.clone())))
        .collect();
    let shared_libraries = selected
        .iter()
        .filter_map(|tid| Some((named(tid), shared_libraries.remove(tid)?)))
        .collect();
    let plugins = selected
        .iter()
        .filter_map(|tid| Some((named(tid), plugins.remove(tid)?)))
        .collect();

    let mut exports = std::collections::BTreeMap::new();
    for tid in selected.iter().filter(|_| req.export) {
        let package = &req.graph.packages[tid.0].package;
        let kind = find_target(package, &tid.1).map(|target| target.kind);
        if kind.is_some_and(TargetKind::is_library_like) {
            let links_cxx = target_languages
                .get(tid)
                .is_some_and(|languages| languages.contains(&SourceLanguage::Cxx));
            let mut export = library_export(
                tid,
                &resolved_deps,
                req,
                &output_for_target,
                &module_tables,
                links_cxx,
            )?;
            let needed = std_module::requests(None, &export.libraries, &std_providers, None);
            let compatible = compatible_runtime(&needed, &[], &library_commands, &export.libraries);
            let companion = std_module::companion(&needed, compatible).map_err(|reason| {
                BuildError::PlannedStandard(PlannedStandardError::StdModuleLink {
                    target: format_target_id(tid, req.graph),
                    reason,
                })
            })?;
            if let Some(object) = companion {
                // '+' is outside the target-name grammar. Share the first
                // archive across all selected exports using this provider.
                let name = req.dialect.static_library_name(&format!("{}+std", tid.1));
                let output = object.std.with_file_name(name);
                export.libraries.push(std_module::install_archive(
                    &mut actions,
                    object,
                    output,
                    req.toolchain.ar.path().to_path_buf(),
                    req.archiver_windows_rsp_quoting,
                ));
            }
            for file in &export.libraries {
                if !default_outputs.contains(file) {
                    default_outputs.push(file.clone());
                }
            }
            exports.insert(named(tid), export);
        }
    }

    Ok(BuildGraph {
        actions,
        dialect: req.dialect,
        default_outputs,
        target_outputs,
        shared_libraries,
        exports,
        plugins,
        planned_packages: package_names.into_iter().collect(),
        build_context_packages: BTreeSet::new(),
        compile_commands,
        standard_violations,
        standard_compat_violations,
        pch_notes,
    })
}

/// The compile, with `flags`, that precompiles `header` into `dir`.
fn precompile(
    flags: &CompileAction,
    format: PchFormat,
    header: Utf8PathBuf,
    dir: &camino::Utf8Path,
    req: &PlanRequest<'_>,
) -> (CompileAction, Box<PrecompiledHeader>) {
    let language = flags.standard.language();
    let (source, object, artifact, stub) = match format {
        // GCC reads `pch.h.gch` in place of `pch.h`.
        PchFormat::Gcc => {
            let artifact = dir.join("pch.h.gch");
            (
                dir.join("pch-source.h"),
                artifact.clone(),
                artifact,
                Some(dir.join("pch.h")),
            )
        }
        PchFormat::Clang => {
            let artifact = dir.join("pch.pch");
            (header.clone(), artifact.clone(), artifact, None)
        }
        PchFormat::Msvc => {
            let stub = dir.join(match language {
                SourceLanguage::C => "pch.c",
                SourceLanguage::Cxx => "pch.cpp",
            });
            (
                stub.clone(),
                dir.join("pch.obj"),
                dir.join("pch.pch"),
                Some(stub),
            )
        }
    };
    let pch = Box::new(PrecompiledHeader {
        format,
        header,
        artifact: artifact.clone(),
        stub,
    });
    let action = CompileAction {
        source,
        depfile: Some(depfile_path(&object)),
        object,
        mode: CompileMode::Precompile(pch.clone()),
        clang_depfile: req.clang_cl.contains(&language) && req.compiler_wrapper.is_none(),
        description: format!("PCH {artifact}"),
        ..flags.clone()
    };
    (action, pch)
}

// ---------------------------------------------------------------------------
// internal: target IDs and lookups
// ---------------------------------------------------------------------------

/// Stable identifier for a target within a [`PackageGraph`]: the index of
/// its package in `graph.packages` and its target name.
pub(crate) type TargetId = (usize, String);

/// One resolved edge of the target dependency graph.  Alias
/// resolution has already happened - `to` is a concrete
/// (package, target), never a pre-alias bare name - and the edge
/// carries the visibility declared on the manifest entry.  The
/// `public` classification feeds the standard-compatibility
/// pass, which propagates interface requirements along public edges
/// (D5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TargetDepEdge {
    pub(crate) to: TargetId,
    pub(crate) public: bool,
}

/// Find a target by name within a package's manifest.  Target
/// names are unique within a package, so this returns the sole
/// match (or `None`).
pub(crate) fn find_target<'a>(pkg: &'a Package, name: &str) -> Option<&'a Target> {
    pkg.targets.iter().find(|t| t.name.as_str() == name)
}

pub(crate) fn lookup_target<'a>(
    tid: &TargetId,
    graph: &'a PackageGraph,
) -> Result<&'a Target, BuildError> {
    let pkg = &graph.packages[tid.0];
    find_target(&pkg.package, &tid.1).ok_or_else(|| BuildError::UnknownTargetInPackage {
        package: pkg.package.name.as_str().to_owned(),
        target: tid.1.clone(),
    })
}

/// The build script `tid` names, when it names one and not a target.
fn script_of<'a>(req: &PlanRequest<'a>, tid: &TargetId) -> Option<&'a BuildScript> {
    req.build_scripts
        .iter()
        .find(|script| script.package == tid.0 && script.name() == tid.1)
}

/// The executable target `script` is lowered as.
fn executable_of(script: &BuildScript) -> Target {
    Target {
        name: cabin_core::TargetName::new("build").expect("a valid target name"),
        kind: TargetKind::Executable,
        sources: vec![script.source.clone()],
        include_dirs: Vec::new(),
        defines: Vec::new(),
        interface_defines: Vec::new(),
        deps: Vec::new(),
        required_features: Vec::new(),
        // Not the package's `gnu-extensions`.
        language: cabin_core::LanguageStandardSettings {
            gnu_extensions: Some(cabin_core::GnuExtensions::Off),
            ..Default::default()
        },
        links: None,
        conditional_sources: Vec::new(),
        conditional_interface_defines: Vec::new(),
        instruction_sets: std::collections::BTreeMap::new(),
        fp_contract: None,
        float_store: false,
        header_units: std::collections::BTreeMap::new(),
        pch: cabin_core::PrecompiledHeaders::default(),
    }
}

/// The standards a script compiles with, given the library targets
/// whose interfaces it sees.
fn script_standards(
    visible: &[TargetId],
    req: &PlanRequest<'_>,
) -> Result<ResolvedLanguageStandards, BuildError> {
    use cabin_core::InterfaceRequirement::Requirement;
    let (mut c, mut cxx) = (Vec::new(), Vec::new());
    for tid in visible {
        let package = &req.graph.packages[tid.0].package;
        let target = lookup_target(tid, req.graph)?;
        let standards = req
            .language_standards
            .get(&tid.0)
            .copied()
            .unwrap_or_default();
        if cabin_core::imposes_requirement(target, &package.language, SourceLanguage::C)
            && let Some(interface) = cabin_core::interface_c(&standards, &package.language, target)
            && let Requirement(required) = interface.requirement
        {
            c.push(required);
        }
        if cabin_core::imposes_requirement(target, &package.language, SourceLanguage::Cxx)
            && let Some(interface) =
                cabin_core::interface_cxx(&standards, &package.language, target)
            && let Requirement(required) = interface.requirement
        {
            cxx.push(required);
        }
    }
    let source = cabin_core::LanguageStandardSource::Package;
    Ok(ResolvedLanguageStandards {
        c: Some(cabin_core::ResolvedStandard {
            standard: within(cabin_core::CStandard::C11, &c),
            source,
        }),
        cxx: Some(cabin_core::ResolvedStandard {
            standard: within(cabin_core::CxxStandard::Cxx17, &cxx),
            source,
        }),
    })
}

/// `default`, raised to the newest minimum in `required` and then
/// lowered to the oldest maximum.  When no level satisfies them all,
/// the result breaks a minimum, which the interface check reports.
fn within<S: cabin_core::StandardLevel>(
    default: S,
    required: &[cabin_core::StandardRequirement<S>],
) -> S {
    let raised = required.iter().map(|r| r.min()).fold(default, S::max);
    required.iter().filter_map(|r| r.max()).fold(raised, S::min)
}

pub(crate) fn format_target_id(tid: &TargetId, graph: &PackageGraph) -> String {
    format!("{}:{}", graph.packages[tid.0].package.name.as_str(), tid.1)
}

// ---------------------------------------------------------------------------
// internal: interface-standard compatibility
// ---------------------------------------------------------------------------

/// Pre-build interface-standard compatibility: a consuming target's
/// effective implementation standard must fall inside the declared
/// interface range of every library-like dependency whose interface it
/// sees (a direct dependency, or one re-exported through public edges;
/// see `collect_interface`), per language the consumer compiles.
/// Range membership on the chronological chain is a compatibility
/// policy, not a proof of header validity - see
/// `docs/language-standards.md`.
///
/// Incompatibilities are *recorded* on the consumer's first compile
/// of the offending language, a module source's when it has one,
/// rather than failing the plan: the `cabin check` rewrite prunes
/// dependency compiles after planning, all but those of module
/// sources, and an incompatibility between two dependencies whose
/// compiles are all pruned must not gate the command.
/// `validate_planned_standards` surfaces the survivors.
fn enforce_interface_standards(
    tid: &TargetId,
    target: &Target,
    prepared: &[PreparedSource],
    visible: &[TargetId],
    pkg_standards: ResolvedLanguageStandards,
    req: &PlanRequest<'_>,
    violations: &mut Vec<StandardViolation>,
) -> Result<(), BuildError> {
    let object_of = |language: SourceLanguage| {
        let compiled = || prepared.iter().filter(|p| p.language == language);
        let module = compiled().find(|p| p.importable);
        module
            .or_else(|| compiled().next())
            .map(|p| p.object.clone())
    };
    for dep_tid in visible {
        let dep_target = lookup_target(dep_tid, req.graph)?;
        if !dep_target.kind.is_library_like() {
            continue;
        }
        let dep_pkg = &req.graph.packages[dep_tid.0].package;
        let dep_standards = req
            .language_standards
            .get(&dep_tid.0)
            .copied()
            .unwrap_or_default();
        // A `None` requirement or consumer standard cannot happen
        // for manifest-derived packages: `imposes_requirement` is
        // true only when some declaration (or a source file, whose
        // standard manifest loading guarantees) backs the language,
        // and the consumer compiles the language, so manifest
        // loading demanded its own standard too.
        if let Some(object) = object_of(SourceLanguage::C)
            && cabin_core::imposes_requirement(dep_target, &dep_pkg.language, SourceLanguage::C)
            && let Some(required) =
                cabin_core::interface_c(&dep_standards, &dep_pkg.language, dep_target)
            && let Some(consumer) = cabin_core::effective_c(&pkg_standards, target)
            && let Some(violation) = interface_violation(
                format_target_id(tid, req.graph),
                format_target_id(dep_tid, req.graph),
                SourceLanguage::C,
                consumer.standard,
                required.requirement,
                required.source,
                object,
            )
        {
            violations.push(violation);
        }
        if let Some(object) = object_of(SourceLanguage::Cxx)
            && cabin_core::imposes_requirement(dep_target, &dep_pkg.language, SourceLanguage::Cxx)
            && let Some(required) =
                cabin_core::interface_cxx(&dep_standards, &dep_pkg.language, dep_target)
            && let Some(consumer) = cabin_core::effective_cxx(&pkg_standards, target)
            && let Some(violation) = interface_violation(
                format_target_id(tid, req.graph),
                format_target_id(dep_tid, req.graph),
                SourceLanguage::Cxx,
                consumer.standard,
                required.requirement,
                required.source,
                object,
            )
        {
            violations.push(violation);
        }
    }
    Ok(())
}

/// The consumer's violation of one direct interface requirement,
/// or `None` when the consumer's level satisfies it.
///
/// A declared `"none"` is deliberately not enforced here: the
/// post-resolution compatibility pass owns it (D9 row 1)
/// together with the per-edge `ignore-interface-standard`
/// override, which must be able to unblock exactly that class -
/// this always-on layer enforces the range bounds, which the
/// override never silences.
fn interface_violation<S: cabin_core::StandardLevel>(
    consumer: String,
    dependency: String,
    language: SourceLanguage,
    consumer_standard: S,
    required: cabin_core::InterfaceRequirement<S>,
    source: InterfaceStandardSource,
    object: Utf8PathBuf,
) -> Option<StandardViolation> {
    let cabin_core::InterfaceRequirement::Requirement(declared) = required else {
        return None;
    };
    let requirement = cabin_core::standard_compatibility::Requirement::from_declared(declared);
    if requirement.satisfied_by(consumer_standard) {
        return None;
    }
    let kind = if consumer_standard < declared.min() {
        InterfaceViolationKind::BelowMinimum {
            min: declared.min().level_str(),
        }
    } else {
        InterfaceViolationKind::AboveMaximum {
            max: declared
                .max()
                .expect("a violated non-forbidden requirement fails one of its bounds")
                .level_str(),
        }
    };
    let requirement_source = match source {
        InterfaceStandardSource::Target => "its target-level interface standard",
        InterfaceStandardSource::Package => "its package-level interface standard",
        InterfaceStandardSource::Workspace => "its workspace-inherited interface standard",
        InterfaceStandardSource::CompileStandard => {
            "its effective implementation standard (no interface standard declared)"
        }
    };
    Some(StandardViolation {
        object,
        error: PlannedStandardError::IncompatibleLanguageStandard(Box::new(
            IncompatibleLanguageStandardError {
                consumer,
                dependency,
                language: language.human_label(),
                consumer_standard: consumer_standard.level_str(),
                required: requirement.to_string(),
                kind,
                requirement_source,
            },
        )),
    })
}

// ---------------------------------------------------------------------------
// internal: manifest-target selector resolution
// ---------------------------------------------------------------------------

fn resolve_selection(
    selectors: &[ManifestTargetSelector],
    graph: &PackageGraph,
    selected_packages: Option<&[usize]>,
) -> Result<Vec<TargetId>, BuildError> {
    let mut out: Vec<TargetId> = Vec::with_capacity(selectors.len());
    for sel in selectors {
        out.push(resolve_top_level_selector(sel, graph, selected_packages)?);
    }
    Ok(out)
}

fn resolve_top_level_selector(
    sel: &ManifestTargetSelector,
    graph: &PackageGraph,
    selected_packages: Option<&[usize]>,
) -> Result<TargetId, BuildError> {
    if let Some(pkg_name) = &sel.package {
        let pkg_idx =
            graph
                .index_of(pkg_name)
                .ok_or_else(|| BuildError::UnknownPackageInTargetSelector {
                    package: pkg_name.clone(),
                    selector: format!("{}:{}", pkg_name, sel.name),
                })?;
        let pkg = &graph.packages[pkg_idx];
        if find_target(&pkg.package, &sel.name).is_none() {
            return Err(BuildError::UnknownTargetInPackage {
                package: pkg_name.clone(),
                target: sel.name.clone(),
            });
        }
        return Ok((pkg_idx, sel.name.clone()));
    }

    // Under an active package selection, an unqualified selector
    // searches only the selected packages, never a root package
    // outside them that the user did not select.
    let candidates: Vec<usize> = if let Some(s) = selected_packages {
        s.to_vec()
    } else {
        // Unqualified selector with no workspace selection
        // active: walk the root first, then every primary.
        let mut root_match: Option<TargetId> = None;
        if let Some(root_idx) = graph.root_package {
            let root = &graph.packages[root_idx];
            if find_target(&root.package, &sel.name).is_some() {
                root_match = Some((root_idx, sel.name.clone()));
            }
        }
        if let Some(tid) = root_match {
            return Ok(tid);
        }
        graph.primary_packages.clone()
    };

    let mut matches: Vec<TargetId> = Vec::new();
    for idx in candidates {
        let pkg = &graph.packages[idx];
        if find_target(&pkg.package, &sel.name).is_some() {
            matches.push((idx, sel.name.clone()));
        }
    }
    match matches.len() {
        0 => Err(BuildError::UnknownTargetReference(sel.name.clone())),
        1 => Ok(matches.into_iter().next().unwrap()),
        _ => Err(BuildError::AmbiguousTarget(
            sel.name.clone(),
            matches
                .iter()
                .map(|(i, t)| format!("{}:{}", graph.packages[*i].package.name.as_str(), t))
                .collect(),
        )),
    }
}

/// Default-buildable targets of the selected packages, split into
/// the buildable set and the targets skipped because their
/// `required-features` are not enabled (with the missing names, for
/// the all-gated diagnostic).
fn default_selection(
    graph: &PackageGraph,
    selected_packages: Option<&[usize]>,
    enabled_features: Option<&HashMap<usize, BTreeSet<String>>>,
) -> (Vec<TargetId>, Vec<(TargetId, Vec<String>)>) {
    let empty = BTreeSet::new();
    let mut out = Vec::new();
    let mut gated = Vec::new();
    let pkg_indices: &[usize] = match selected_packages {
        Some(s) => s,
        None => graph.primary_packages.as_slice(),
    };
    for &pkg_idx in pkg_indices {
        let pkg = &graph.packages[pkg_idx];
        let enabled = enabled_features
            .and_then(|m| m.get(&pkg_idx))
            .unwrap_or(&empty);
        for target in &pkg.package.targets {
            if !target.kind.is_default_buildable() {
                continue;
            }
            let tid = (pkg_idx, target.name.as_str().to_owned());
            let missing = target.missing_required_features(enabled);
            if missing.is_empty() {
                out.push(tid);
            } else {
                gated.push((tid, missing));
            }
        }
    }
    (out, gated)
}

/// Whether the selector's target has all of its
/// `required-features` enabled under `enabled_features`.
/// Unqualified selectors, and selectors that do not resolve to a
/// target, return `true` so resolution diagnostics stay owned by
/// [`plan`].
// The map is always the std-hasher one the CLI builds from the
// feature resolver; a `BuildHasher` parameter would be dead
// flexibility.
#[allow(clippy::implicit_hasher)]
pub fn selector_required_features_met(
    sel: &ManifestTargetSelector,
    graph: &PackageGraph,
    enabled_features: &HashMap<usize, BTreeSet<String>>,
) -> bool {
    selector_gate(sel, graph, enabled_features).is_none()
}

/// Skip feature-gated targets during enumeration, returning their
/// qualified names and missing features in selection order. Explicit
/// requests go through [`plan`] instead and fail on a missing feature.
#[allow(clippy::implicit_hasher)]
pub fn filter_gated_targets(
    selectors: &mut Vec<ManifestTargetSelector>,
    graph: &PackageGraph,
    enabled_features: &HashMap<usize, BTreeSet<String>>,
) -> Vec<(String, Vec<String>)> {
    let mut gated = Vec::new();
    selectors.retain(|sel| {
        if let Some(gate) = selector_gate(sel, graph, enabled_features) {
            gated.push(gate);
            return false;
        }
        true
    });
    gated
}

fn selector_gate(
    sel: &ManifestTargetSelector,
    graph: &PackageGraph,
    enabled_features: &HashMap<usize, BTreeSet<String>>,
) -> Option<(String, Vec<String>)> {
    let package = sel.package.as_ref()?;
    let idx = graph.index_of(package)?;
    let target = graph.packages[idx]
        .package
        .targets
        .iter()
        .find(|t| t.name.as_str() == sel.name)?;
    let empty = BTreeSet::new();
    let missing = target.missing_required_features(enabled_features.get(&idx).unwrap_or(&empty));
    (!missing.is_empty()).then(|| (format!("{package}:{}", sel.name), missing))
}

/// The targets of every kind in the selected packages whose
/// `required-features` are enabled, and those left out, as
/// [`filter_gated_targets`] returns them.
#[allow(clippy::implicit_hasher)]
pub fn select_all_targets(
    graph: &PackageGraph,
    selected_packages: &[usize],
    enabled_features: &HashMap<usize, BTreeSet<String>>,
) -> (Vec<ManifestTargetSelector>, Vec<(String, Vec<String>)>) {
    let mut selected = TargetKind::all()
        .iter()
        .flat_map(|&kind| select_targets_of_kind(graph, Some(selected_packages), kind))
        .collect();
    let gated = filter_gated_targets(&mut selected, graph, enabled_features);
    (selected, gated)
}

/// Package-qualified selectors for every target of `kind` in the
/// selected packages (the primary set when `None`), in package
/// order, then each package's target order.  `cabin test`
/// enumerates its test targets with it.
pub fn select_targets_of_kind(
    graph: &PackageGraph,
    selected_packages: Option<&[usize]>,
    kind: TargetKind,
) -> Vec<ManifestTargetSelector> {
    let pkg_indices: &[usize] = match selected_packages {
        Some(s) => s,
        None => graph.primary_packages.as_slice(),
    };
    let mut out = Vec::new();
    for &pkg_idx in pkg_indices {
        let pkg = &graph.packages[pkg_idx];
        for target in &pkg.package.targets {
            if target.kind == kind {
                out.push(ManifestTargetSelector {
                    package: Some(pkg.package.name.as_str().to_owned()),
                    name: target.name.as_str().to_owned(),
                });
            }
        }
    }
    out
}
