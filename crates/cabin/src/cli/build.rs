use anyhow::bail;
use cabin_build::{BuildError, ManifestTargetSelector};
use cabin_core::TargetKind;

use super::{BuildArgs, Reporter, Result, profile_descriptor};
use crate::cli::build_prep::{
    DevActivation, PreparedWorkspace, WorkspacePipelineArgs, build_prepared, prepare_workspace,
};
use crate::cli::test::select_named_targets;

/// Whether [`build`] produces real artifacts (`cabin build`) or only
/// syntax-checks the selected workspace sources (`cabin check`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BuildMode {
    Build,
    Check,
}

pub(super) fn build(
    args: &BuildArgs,
    reporter: Reporter,
    mode: BuildMode,
    color: cabin_core::ColorChoice,
) -> Result<()> {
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
            dev: if cabin_workspace::selection::needs_dev(
                args.all_targets,
                args.tests,
                args.examples,
                &args.test,
                &args.example,
            ) {
                DevActivation::SelectedPrimaries
            } else {
                DevActivation::Disabled
            },
            build_context: !matches!(mode, BuildMode::Check),
            install: false,
        },
        reporter,
    )?;
    // `build_prepared` emits the shared "wrote …" / "invoking …"
    // verbose lines.
    reporter.verbose(format_args!(
        "cabin: profile = {}",
        prepared.profile.name.as_str()
    ));
    reporter.verbose(format_args!(
        "cabin: build dir = {}",
        prepared.build_dir.display()
    ));
    if let Some(cxx) = &prepared.toolchain.cxx {
        reporter.verbose(format_args!("cabin: c++ compiler = {}", cxx.path));
    }
    if let Some(cc) = &prepared.toolchain.cc {
        reporter.very_verbose(format_args!("cabin: c compiler = {}", cc.path));
    }
    reporter.very_verbose(format_args!(
        "cabin: archiver = {}",
        prepared.toolchain.ar.path
    ));

    let jobs = crate::cli::config::resolve_build_jobs(args.jobs, &prepared.effective_config)?;
    let (_, built) = build_prepared(
        &prepared,
        selected_targets(args, &prepared)?,
        matches!(mode, BuildMode::Check),
        color,
        jobs,
        reporter,
    )?;

    reporter.status(
        "Finished",
        format_args!(
            "`{}` profile [{}] target(s) in {:.2}s",
            prepared.profile.name.as_str(),
            profile_descriptor(&prepared.profile),
            built.elapsed.as_secs_f64(),
        ),
    );

    Ok(())
}

/// The targets `--all-targets` enumerates, or those that `--lib`,
/// `--bin`, `--test`, and `--example` name and `--bins`, `--tests`, and
/// `--examples` enumerate, or `None`, the default selection, when none
/// of them is given.
fn selected_targets(
    args: &BuildArgs,
    prepared: &PreparedWorkspace,
) -> Result<Option<Vec<ManifestTargetSelector>>> {
    if args.all_targets {
        let (selected, gated) = cabin_build::select_all_targets(
            &prepared.graph,
            &prepared.resolved_selection.packages,
            &prepared.enabled_features,
        );
        if !selected.is_empty() {
            return Ok(Some(selected));
        }
        bail!(if gated.is_empty() {
            BuildError::EmptySelectedPackages
        } else {
            BuildError::AllTargetsRequireFeatures { gated }
        });
    }
    let flags: [(&str, &[TargetKind], &[String], bool); 4] = [
        (
            "--lib",
            &[
                TargetKind::Library,
                TargetKind::SharedLibrary,
                TargetKind::Plugin,
                TargetKind::HeaderOnly,
            ],
            &args.lib,
            false,
        ),
        ("--bin", &[TargetKind::Executable], &args.bin, args.bins),
        ("--test", &[TargetKind::Test], &args.test, args.tests),
        (
            "--example",
            &[TargetKind::Example],
            &args.example,
            args.examples,
        ),
    ];
    if flags
        .iter()
        .all(|(_, _, names, every)| names.is_empty() && !every)
    {
        return Ok(None);
    }
    let packages = &prepared.resolved_selection.packages;
    let mut selected = Vec::new();
    let mut gated = Vec::new();
    for (flag, kinds, names, every) in flags {
        let named = select_named_targets(&prepared.graph, packages, kinds, flag, names)?;
        if every {
            let mut others: Vec<ManifestTargetSelector> = kinds
                .iter()
                .flat_map(|&kind| {
                    cabin_build::select_targets_of_kind(&prepared.graph, Some(packages), kind)
                })
                .filter(|target| !named.contains(target))
                .collect();
            gated.extend(cabin_build::planner::filter_gated_targets(
                &mut others,
                &prepared.graph,
                &prepared.enabled_features,
            ));
            selected.extend(others);
        }
        selected.extend(named);
    }
    if !selected.is_empty() {
        return Ok(Some(selected));
    }
    if !gated.is_empty() {
        bail!(BuildError::AllTargetsRequireFeatures { gated });
    }
    let given: Vec<String> = flags
        .iter()
        .filter(|(_, _, _, every)| *every)
        .map(|(flag, ..)| format!("`{flag}s`"))
        .collect();
    bail!(
        "the selected packages have no target for {}",
        given.join(" or ")
    );
}
