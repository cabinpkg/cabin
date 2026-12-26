//! Glue layer for `cabin run`.
//!
//! `cabin run` is a thin wrapper over the same build pipeline
//! `cabin build` runs (workspace load → patches → artifact
//! pipeline → planner → Ninja).  After Ninja produces the
//! linked executable, this module locates the file that the
//! planner emitted for the selected target, populates a
//! deterministic `CABIN_*` environment, and runs the binary as a
//! child process (through the configured `[runner]`, if any) with
//! the user's stdio attached.  Arguments after `--` are forwarded
//! verbatim.
//!
//! The typed `CABIN_*` env overlay is built by
//! `cabin_env::package_env`; this module only orchestrates.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Args;

use cabin_build::ManifestTargetSelector;
use cabin_core::{Package, TargetKind};

use crate::cli::build_prep::{
    DevActivation, WorkspacePipelineArgs, build_prepared, prepare_workspace,
};
use crate::cli::{ToolchainSelectionArgs, WorkspaceSelectionArgs};

#[derive(Debug, Args)]
pub(crate) struct RunArgs {
    /// Path to the cabin.toml manifest.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Build output directory.  Same precedence rules as
    /// `cabin build`: `--build-dir` > `CABIN_BUILD_DIR` >
    /// `[paths] build-dir` config setting > `build` in the
    /// workspace root.
    #[arg(long, value_name = "PATH")]
    pub build_dir: Option<PathBuf>,

    /// Build with optimizations.
    ///
    /// Compatibility alias for `--profile release`; cannot be
    /// used together with `--profile`.
    #[arg(short = 'r', long, conflicts_with = "profile")]
    pub release: bool,

    /// Build profile (`dev`, `release`, or any custom profile
    /// declared in `[profile.<name>]`).  Defaults to the config
    /// `build.profile`, else `dev`.
    #[arg(long, value_name = "NAME")]
    pub profile: Option<String>,

    /// Build and run the named `executable` target.
    #[arg(long = "bin", value_name = "NAME", conflicts_with = "example")]
    pub bin: Option<String>,

    /// Build and run the named `example` target, with the selected
    /// packages' dev-dependencies active.
    #[arg(long = "example", value_name = "NAME")]
    pub example: Option<String>,

    /// Path to a directory containing the local JSON package index.
    #[arg(long, value_name = "PATH")]
    pub index_path: Option<PathBuf>,

    /// Sparse HTTP index URL to read package metadata from.
    #[arg(long, value_name = "URL")]
    pub index_url: Option<String>,

    /// Override the default artifact cache directory.
    #[arg(long, value_name = "PATH")]
    pub cache_dir: Option<PathBuf>,

    #[arg(long, conflicts_with = "frozen", help = super::LOCKED_HELP)]
    pub locked: bool,

    #[arg(long, help = super::FROZEN_HELP)]
    pub frozen: bool,

    /// Forbid network access.
    #[arg(long)]
    pub offline: bool,

    /// Enable named features.
    #[arg(short = 'F', long, value_name = "FEATURES")]
    pub features: Vec<String>,

    /// Enable every declared feature.
    #[arg(long)]
    pub all_features: bool,

    /// Disable default features.
    #[arg(long)]
    pub no_default_features: bool,

    /// Workspace package-selection flags.
    #[command(flatten)]
    pub workspace_selection: WorkspaceSelectionArgs,

    /// Toolchain-selection flags.
    #[command(flatten)]
    pub toolchain: ToolchainSelectionArgs,

    /// Disable every active patch / source-replacement entry.
    #[arg(long)]
    pub no_patches: bool,

    /// Number of parallel jobs to use for the build phase.
    ///
    /// Precedence: this flag > `CABIN_BUILD_JOBS` env var >
    /// `[build] jobs` config setting > backend default.  The
    /// value must be a positive integer; `0` is rejected.
    /// Cabin does not forward `--jobs` to the executed
    /// program; arguments after `--` (which may include their
    /// own `--jobs`) reach the program verbatim.
    #[arg(short = 'j', long = "jobs", value_name = "N")]
    pub jobs: Option<cabin_core::BuildJobs>,

    /// Arguments forwarded to the executed program.  Everything
    /// after `--` is passed verbatim.
    #[arg(trailing_var_arg = true)]
    pub args: Vec<OsString>,
}

/// Run `cabin run`: build and execute a selected binary target.
///
/// Returns an `ExitCode` so the spawned program's exit status
/// becomes Cabin's own exit status.  Failing to start the
/// program, a program ended by a signal, or any pipeline error
/// surfaces as an [`anyhow::Error`] and Cabin exits non-zero from
/// the top-level dispatcher.
pub(crate) fn run(
    args: &RunArgs,
    reporter: crate::cli::term_verbosity::Reporter,
    color: cabin_core::ColorChoice,
) -> Result<ExitCode> {
    let prepared = prepare_workspace(
        &WorkspacePipelineArgs {
            manifest_path: args.manifest_path.as_deref(),
            offline: args.offline,
            cache_dir: args.cache_dir.as_deref(),
            build_dir: args.build_dir.as_deref(),
            locked: args.locked,
            frozen: args.frozen,
            no_patches: args.no_patches,
            features: &args.features,
            all_features: args.all_features,
            no_default_features: args.no_default_features,
            index_path: args.index_path.as_deref(),
            index_url: args.index_url.as_deref(),
            profile: args.profile.as_deref(),
            release: args.release,
            workspace_selection: &args.workspace_selection,
            toolchain: &args.toolchain,
            // An example may depend on dev-dependencies.
            dev: if args.example.is_some() {
                DevActivation::SelectedPrimaries
            } else {
                DevActivation::Disabled
            },
            build_context: true,
            install: false,
        },
        reporter,
    )?;

    let run_target = pick_run_target(
        &prepared.graph,
        &prepared.resolved_selection.packages,
        args.bin.as_deref(),
        args.example.as_deref(),
        &prepared.enabled_features,
    )?;
    let jobs = crate::cli::config::resolve_build_jobs(args.jobs, &prepared.effective_config)?;
    // `built` holds the build-directory lock until the program exits,
    // so no collection or `cabin clean` removes it while it runs.
    let (plan_graph, built) = build_prepared(
        &prepared,
        Some(vec![ManifestTargetSelector {
            package: Some(run_target.package_name.as_str().to_owned()),
            name: run_target.target_name.clone(),
        }]),
        false,
        color,
        jobs,
        reporter,
    )?;

    // Cargo-style `Finished` banner so `cabin run` shows the
    // same build summary as `cabin build` before handing off to
    // the executed program.
    reporter.status(
        "Finished",
        format_args!(
            "`{}` profile [{}] target(s) in {:.2}s",
            prepared.profile.name.as_str(),
            crate::cli::profile_descriptor(&prepared.profile),
            built.elapsed.as_secs_f64(),
        ),
    );

    let executable = plan_graph
        .target_outputs
        .get(&(
            run_target.package_name.as_str().to_owned(),
            run_target.target_name.clone(),
        ))
        .map(|path| path.as_std_path().to_path_buf())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "build graph did not produce an executable for `{}:{}`",
                run_target.package_name,
                run_target.target_name,
            )
        })?;
    let target = &prepared.platform.target;
    if prepared.runner.is_empty() && !prepared.platform.runs_on_build_machine() {
        bail!(
            "built `{}` for {target}, but did not run it: the build machine cannot run {target} executables; configure a `[runner]` for {target} to run it",
            display_run_path(&executable, &prepared.manifest_path),
        );
    }

    // The program inherits Cabin's environment with the `CABIN_*`
    // package overlay applied on top.
    let in_use = std::env::var_os(cabin_env::CABIN_BUILD_DIRS_IN_USE);
    let mut env_overlay = cabin_env::package_env(&cabin_env::PackageEnvInputs {
        manifest_dir: &run_target.manifest_dir,
        manifest_path: &run_target.manifest_path,
        package_name: run_target.package_name.as_str(),
        package_version: &run_target.package_version,
        profile: prepared.profile.name.as_str(),
        build_root: &prepared.build_root,
        profile_dir: &cabin_build::layout::profile_dir(&prepared.build_dir, &prepared.profile.name),
        inherited_build_dirs_in_use: in_use.as_deref(),
    });
    add_loaded_files(
        &mut env_overlay,
        &plan_graph,
        run_target.package_name.as_str(),
        &run_target.target_name,
    )?;

    let mut shown = prepared.runner.clone();
    shown.push(display_run_path(&executable, &prepared.manifest_path));
    reporter.status("Running", format_args!("`{}`", shown.join(" ")));

    // Working directory: mirror Cargo by inheriting the user's
    // current working directory.  Trailing args (`cabin run --
    // a b`) are forwarded to the spawned program verbatim; clap
    // strips the `--` separator before we see the vec.
    let mut command = match prepared.runner.split_first() {
        Some((program, runner_args)) => {
            let mut command = std::process::Command::new(program);
            command.args(runner_args).arg(&executable);
            command
        }
        None => std::process::Command::new(&executable),
    };
    command.envs(env_overlay.iter().map(|(k, v)| (k.as_str(), v.as_os_str())));
    // Registry credentials (the registry token and the GitHub Actions
    // OIDC request token) are Cabin's inputs: scrub them so package code
    // cannot read them.
    command.env_remove(cabin_env::CABIN_REGISTRY_TOKEN);
    command.env_remove(cabin_env::ACTIONS_ID_TOKEN_REQUEST_TOKEN);
    command.args(args.args.iter());
    let status = command.status().with_context(|| {
        format!(
            "failed to start `{}` ({}:{})",
            command.get_program().display(),
            run_target.package_name,
            run_target.target_name
        )
    })?;
    let Some(code) = status.code() else {
        // No exit code: on Unix a signal ended the process Cabin
        // started, and the status names that signal.  `ExitCode` cannot
        // carry a signal, so this exits 1 like any other error.
        bail!(
            "`{}` did not exit normally: {status}",
            command.get_program().display()
        );
    };
    Ok(ExitCode::from(exit_code_byte(code)))
}

/// Map the spawned program's exit code onto `cabin run`'s own.  Codes
/// outside `u8` range (Windows reports full 32-bit statuses)
/// collapse to `1` rather than being masked: `256 & 0xff` would
/// report a failing program as success.
fn exit_code_byte(code: i32) -> u8 {
    u8::try_from(code).unwrap_or(1)
}

/// Resolved run target.  The orchestration layer narrows to
/// exactly one of these before invoking the planner.
#[derive(Debug, Clone)]
struct RunTarget {
    package_name: cabin_core::PackageName,
    package_version: String,
    target_name: String,
    manifest_dir: PathBuf,
    manifest_path: PathBuf,
}

fn pick_run_target(
    graph: &cabin_workspace::PackageGraph,
    selected_packages: &[usize],
    bin: Option<&str>,
    example: Option<&str>,
    enabled_features: &std::collections::HashMap<usize, BTreeSet<String>>,
) -> Result<RunTarget> {
    let pool: Vec<usize> = if selected_packages.is_empty() {
        (0..graph.packages.len()).collect()
    } else {
        selected_packages.to_vec()
    };
    if let Some(name) = example {
        return find_target(graph, &pool, name, TargetKind::Example, "--example");
    }
    if let Some(name) = bin {
        // Explicit `--bin` requests stay hard errors on gated
        // targets: the planner reports the missing features.
        return find_target(graph, &pool, name, TargetKind::Executable, "--bin");
    }
    // Without `--bin`, exactly one executable in the selected
    // packages must be buildable.  Feature-gated executables are
    // skipped, as in the default build selection; an ambiguous
    // selection lists every candidate.
    let empty_features = BTreeSet::new();
    let mut candidates: Vec<RunTarget> = Vec::new();
    let mut gated = Vec::new();
    for &idx in &pool {
        let pkg = &graph.packages[idx];
        let enabled = enabled_features.get(&idx).unwrap_or(&empty_features);
        for target in &pkg.package.targets {
            if target.kind == TargetKind::Executable {
                let run_target = make_run_target(
                    &pkg.package,
                    &pkg.manifest_path,
                    &pkg.manifest_dir,
                    target.name.as_str(),
                );
                let missing = target.missing_required_features(enabled);
                if missing.is_empty() {
                    candidates.push(run_target);
                } else {
                    gated.push((run_target, missing));
                }
            }
        }
    }
    if candidates.is_empty() {
        // Keep the planner's concrete feature suggestion for a single executable.
        if gated.len() > 1 {
            let requirements = gated
                .into_iter()
                .map(|(t, missing)| (format!("{}:{}", t.package_name, t.target_name), missing))
                .collect();
            bail!(cabin_build::BuildError::AllTargetsOfKindRequireFeatures {
                kind: TargetKind::Executable,
                gated: requirements,
            });
        }
        if let Some((only, _)) = gated.pop() {
            return Ok(only);
        }
        bail!("no `executable` target found in the selected packages; declare one to run it");
    }
    if candidates.len() > 1 {
        let listed: Vec<String> = candidates
            .iter()
            .map(|t| format!("{}:{}", t.package_name, t.target_name))
            .collect();
        bail!(
            "multiple `executable` targets found in the selected packages; pass `--bin <name>` to disambiguate. Candidates: {}",
            listed.join(", ")
        );
    }
    Ok(candidates.into_iter().next().expect("len==1 above"))
}

fn find_target(
    graph: &cabin_workspace::PackageGraph,
    pool: &[usize],
    name: &str,
    expected_kind: TargetKind,
    flag: &str,
) -> Result<RunTarget> {
    // Walk every selected package before reporting a kind
    // mismatch: a `library` named `foo` in pkg A must not
    // mask an `executable` named `foo` in pkg B because
    // A is iterated first.
    let mut candidates: Vec<RunTarget> = Vec::new();
    let mut other_kind: Option<TargetKind> = None;
    for &idx in pool {
        let pkg = &graph.packages[idx];
        for target in &pkg.package.targets {
            if target.name.as_str() != name {
                continue;
            }
            if target.kind != expected_kind {
                other_kind.get_or_insert(target.kind);
                continue;
            }
            candidates.push(make_run_target(
                &pkg.package,
                &pkg.manifest_path,
                &pkg.manifest_dir,
                target.name.as_str(),
            ));
        }
    }
    if candidates.is_empty() {
        if let Some(kind) = other_kind {
            bail!(
                "{flag} `{name}` matched a target of kind `{}`; expected `{}`",
                kind.as_str(),
                expected_kind.as_str()
            );
        }
        bail!("{flag} `{name}` was not found in the selected packages");
    }
    if candidates.len() > 1 {
        let owners: Vec<String> = candidates
            .iter()
            .map(|t| t.package_name.to_string())
            .collect();
        bail!(
            "{flag} `{name}` is ambiguous; declared by packages: {}",
            owners.join(", ")
        );
    }
    Ok(candidates.into_iter().next().expect("len==1 above"))
}

fn make_run_target(
    package: &Package,
    manifest_path: &Path,
    manifest_dir: &Path,
    target_name: &str,
) -> RunTarget {
    RunTarget {
        package_name: package.name.clone(),
        package_version: package.version.to_string(),
        target_name: target_name.to_owned(),
        manifest_dir: manifest_dir.to_path_buf(),
        manifest_path: manifest_path.to_path_buf(),
    }
}

/// Render the executable path for the `Running` banner so it
/// reads like cargo's `Running target/debug/foo` line - the
/// path relative to the invoked manifest's directory (the
/// "project root" the user sees).  If the executable lives
/// outside that tree (an out-of-tree `--build-dir`), fall back
/// to the absolute path so the line still points at the file
/// being executed.
fn display_run_path(executable: &Path, manifest_path: &Path) -> String {
    manifest_path
        .parent()
        .and_then(|base| executable.strip_prefix(base).ok())
        .map_or_else(
            || executable.display().to_string(),
            |rel| rel.display().to_string(),
        )
}

/// Give `env` what the program `package:target` finds the files it
/// loads by.  Each `plugin` target its `deps` name
/// ([`cabin_build::BuildGraph::plugins`]) is in `CABIN_PLUGIN_<NAME>`,
/// the target's name in upper case with `_` for every other character.
/// On Windows, `PATH` has, ahead of the inherited one, the directories
/// of the shared libraries the program loads
/// ([`cabin_build::BuildGraph::shared_libraries`]): Windows finds a DLL
/// outside the program's own directory nowhere else.  Elsewhere the
/// program's run path names them.
pub(crate) fn add_loaded_files(
    env: &mut BTreeMap<String, OsString>,
    graph: &cabin_build::BuildGraph,
    package: &str,
    target: &str,
) -> Result<()> {
    let key = (package.to_owned(), target.to_owned());
    for (plugin, file) in graph.plugins.get(&key).into_iter().flatten() {
        let name: String = plugin
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        let variable = format!("CABIN_PLUGIN_{name}");
        let file = OsString::from(file.as_str());
        // `deps` may name one plugin twice.
        if env
            .insert(variable.clone(), file.clone())
            .is_some_and(|first| first != file)
        {
            bail!(
                "`{package}:{target}` depends on two plugins that `{variable}` would name; rename one of the two targets"
            );
        }
    }
    let Some(loaded) = graph.shared_libraries.get(&key).filter(|_| cfg!(windows)) else {
        return Ok(());
    };
    let inherited = std::env::var_os("PATH");
    let inherited = inherited.iter().flat_map(std::env::split_paths);
    let dirs = loaded.iter().filter_map(|file| file.parent());
    let dirs = dirs.map(PathBuf::from);
    let path = std::env::join_paths(dirs.chain(inherited)).with_context(|| {
        format!("cannot put the shared libraries of `{package}:{target}` on PATH")
    })?;
    env.insert("PATH".to_owned(), path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::ffi::OsStr;

    use cabin_core::{PackageName, Target, TargetName};
    use cabin_workspace::{PackageKind, WorkspacePackage};

    /// Parse `cabin run <tail>`.
    fn parse(tail: &[impl AsRef<OsStr>]) -> Result<RunArgs, clap::Error> {
        use clap::Parser as _;
        let head = ["cabin", "run"].map(OsStr::new);
        let cli = crate::cli::Cli::try_parse_from(
            head.into_iter().chain(tail.iter().map(AsRef::as_ref)),
        )?;
        match cli.command {
            Some(crate::cli::Command::Run(args)) => Ok(args),
            other => panic!("expected `cabin run`, got {other:?}"),
        }
    }

    #[test]
    fn options_before_the_arguments_are_cabins() {
        let args = parse(&["-j2", "-papp", "one", "-j", "--", "-x"]).unwrap();
        assert!(args.jobs.is_some());
        assert_eq!(args.workspace_selection.package, ["app"]);
        assert_eq!(args.args, ["one", "-j", "--", "-x"]);
        assert_eq!(parse(&["--", "-j2"]).unwrap().args, ["-j2"]);
        let err = parse(&["--unknown"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
    }

    #[test]
    #[cfg(unix)]
    fn arguments_need_not_be_utf_8() {
        use std::os::unix::ffi::OsStrExt as _;
        let raw = OsStr::from_bytes(b"\xff");
        assert_eq!(parse(&[OsStr::new("--"), raw]).unwrap().args, [raw]);
    }

    #[test]
    fn exit_code_byte_maps_out_of_range_codes_to_failure() {
        assert_eq!(exit_code_byte(0), 0);
        assert_eq!(exit_code_byte(3), 3);
        assert_eq!(exit_code_byte(255), 255);
        assert_eq!(exit_code_byte(256), 1);
        assert_eq!(exit_code_byte(-1), 1);
    }

    fn target(name: &str, kind: TargetKind) -> Target {
        Target {
            name: TargetName::new(name).unwrap(),
            kind,
            sources: Vec::new(),
            include_dirs: Vec::new(),
            defines: Vec::new(),
            deps: Vec::new(),
            required_features: Vec::new(),
            language: Default::default(),
            links: None,
            interface_defines: Vec::new(),
            conditional_sources: Vec::new(),
            conditional_interface_defines: Vec::new(),
            instruction_sets: std::collections::BTreeMap::new(),
            fp_contract: None,
            float_store: false,
            strict_aliasing: true,
            wrapv: false,
            objc_arc: false,
            header_units: std::collections::BTreeMap::new(),
            pch: cabin_core::PrecompiledHeaders::default(),
        }
    }

    fn workspace_package(name: &str, targets: Vec<Target>) -> WorkspacePackage {
        let package = Package::new(
            PackageName::new(name).unwrap(),
            semver::Version::parse("0.1.0").unwrap(),
            targets,
            Vec::new(),
        )
        .unwrap();
        WorkspacePackage {
            package,
            manifest_path: PathBuf::from(format!("{name}/cabin.toml")),
            manifest_dir: PathBuf::from(name),
            inherits_from: None,
            deps: Vec::new(),
            kind: PackageKind::Local,
        }
    }

    fn two_pkg_graph(packages: Vec<WorkspacePackage>) -> cabin_workspace::PackageGraph {
        cabin_workspace::PackageGraph {
            root_manifest_path: PathBuf::from("ws/cabin.toml"),
            root_dir: PathBuf::from("ws"),
            is_workspace_root: true,
            root_package: None,
            root_settings: Default::default(),
            primary_packages: (0..packages.len()).collect(),
            default_members: (0..packages.len()).collect(),
            excluded_members: Vec::new(),
            packages,
        }
    }

    #[test]
    fn find_target_returns_executable_even_when_earlier_package_has_same_name_library() {
        // Regression: pkg[0] declares a `library` named "shared"
        // and pkg[1] declares an `executable` named "shared".
        // `find_target` must not bail on pkg[0]'s wrong-kind match
        // before reaching pkg[1].
        let graph = two_pkg_graph(vec![
            workspace_package("lib_pkg", vec![target("shared", TargetKind::Library)]),
            workspace_package("exe_pkg", vec![target("shared", TargetKind::Executable)]),
        ]);
        let chosen = find_target(&graph, &[0, 1], "shared", TargetKind::Executable, "--bin")
            .expect("an executable candidate exists in pkg[1]");
        assert_eq!(chosen.package_name.as_str(), "exe_pkg");
        assert_eq!(chosen.target_name, "shared");
    }

    #[test]
    fn find_target_reports_kind_mismatch_when_no_executable_candidate_exists() {
        let graph = two_pkg_graph(vec![workspace_package(
            "lib_pkg",
            vec![target("shared", TargetKind::Library)],
        )]);
        let err = find_target(&graph, &[0], "shared", TargetKind::Executable, "--bin")
            .expect_err("a library-only match must produce a kind-mismatch error");
        let msg = err.to_string();
        assert!(
            msg.contains("matched a target of kind") && msg.contains("library"),
            "expected kind-mismatch wording, got: {msg}",
        );
    }

    #[test]
    fn find_target_reports_not_found_when_name_missing() {
        let graph = two_pkg_graph(vec![
            workspace_package("a", vec![target("foo", TargetKind::Executable)]),
            workspace_package("b", vec![target("bar", TargetKind::Executable)]),
        ]);
        let err = find_target(&graph, &[0, 1], "missing", TargetKind::Executable, "--bin")
            .expect_err("absent target name must produce a not-found error");
        assert!(
            err.to_string().contains("not found"),
            "expected not-found wording, got: {err}",
        );
    }
}
