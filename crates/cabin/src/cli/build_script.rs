//! Running a prepared workspace's build scripts before its build.
//!
//! A script's executable is a unit of the build context, and what the
//! script reports changes the plan of the units it prepares.  So the
//! scripts run in steps.  Each step plans the whole build with what the
//! scripts before it reported, has Ninja build only its own scripts'
//! executables and the programs those may run, and then runs its
//! scripts, or takes what one reported last time while that still holds
//! ([`cabin_build_script::load`]).  The build itself is the plan after
//! the last step.
//!
//! A step's Ninja file is the whole build's, not the build context's
//! alone: when Ninja compacts its log of header dependencies, it drops
//! those of every output the file it was given does not build.  The
//! sources a script yet to run generates are no part of a step's plan,
//! so after such a compaction they compile once more.

use std::ffi::OsString;

use anyhow::{Context as _, Result};
use cabin_build::{BuildScriptOutput, response_files::build_names_file};
use camino::{Utf8Path, Utf8PathBuf};

use super::build_prep::{
    BuildScriptOutputs, PreparedWorkspace, build_script_inputs, plan_build_context,
    plan_target_context, validate_compiles,
};
use super::ninja::{self, Locks};
use crate::cli::term_verbosity::Reporter;

/// Run `scripts`, the build scripts of `prepared` the build needs, and
/// return what they reported with the locks they ran under, which the
/// build goes on under. Module probes and compilers asked for the flags
/// in a response file also need the locked directory.
/// `selected` and `check` are the build's
/// ([`super::build_prep::build_prepared`]).
pub(crate) fn run(
    prepared: &PreparedWorkspace,
    scripts: &[cabin_build::BuildScript],
    selected: Option<&Vec<cabin_build::ManifestTargetSelector>>,
    check: bool,
    color: cabin_core::ColorChoice,
    jobs: Option<cabin_core::BuildJobs>,
    reporter: Reporter,
) -> Result<(BuildScriptOutputs, Option<Locks>)> {
    let mut outputs = BuildScriptOutputs::default();
    let profile_dir = cabin_build::layout::profile_dir(&prepared.build_dir, &prepared.profile.name);
    // The other raw flags, a dependency's, come from a build script, which
    // runs under these locks.
    let build_machine = prepared.build_context.as_ref().map(|c| &c.build_flags);
    let named = build_names_file(&prepared.prep.build_flags, build_machine);
    let (graph, root) = (&prepared.graph, &prepared.build_root);
    let mut locks = if named {
        Some(ninja::lock_directories(
            graph,
            root,
            &profile_dir,
            reporter,
        )?)
    } else {
        ninja::lock_for_probes(graph, root, &profile_dir, reporter)?
    };
    let Some(context) = &prepared.build_context else {
        return Ok((outputs, locks));
    };
    // What a script is told of the context it prepares units of.
    let side = |script: &cabin_build::BuildScript| {
        if script.build_context {
            (
                &context.enabled_features,
                &context.detection_report,
                &context.platform,
            )
        } else {
            (
                &prepared.enabled_features,
                &prepared.detection_report,
                &prepared.platform,
            )
        }
    };
    // The build context builds against the same SDK as the target's when
    // its compilers are the target's and that SDK is their default.
    let shared_sdk = !context.cross && !prepared.configured_sysroot;
    let mut toolchains = [None, None];
    let build_root = utf8(&prepared.build_root)?;

    // No executable links or runs a target-context unit, so the scripts
    // preparing those take one step together.
    // shortcut: each script preparing build-context units is a step of
    // its own, a plan and a Ninja run, since a later script may link
    // what it prepares; group them by depth when a build has many.
    let (build_machine, target) =
        scripts.split_at(scripts.partition_point(|script| script.build_context));
    let steps = build_machine
        .chunks(1)
        .chain([target])
        .filter(|step| !step.is_empty());
    for (index, step) in steps.enumerate() {
        let context_graph = plan_build_context(prepared, context, scripts, &outputs[1])?;
        // Only the build context's graph is checked here: the step
        // compiles nothing else, and a script can still change the
        // target's graph.  For example, GCC precompiles no C++ header of
        // a target for which a script generates a module.  A later script
        // can change this graph in the same way; the check does not wait
        // for that.
        let headers = validate_compiles(&context_graph);
        // The plan builds each script and every executable one may run.
        let built = |package: usize, target: &str| {
            let package = prepared.graph.packages[package].package.name.as_str();
            context_graph.target_outputs[&(package.to_owned(), target.to_owned())].clone()
        };
        let mut runs = Vec::new();
        for script in step {
            let inputs =
                build_script_inputs(prepared, context, script.package, script.build_context)?;
            let tools: Vec<_> = inputs
                .tools
                .into_iter()
                .map(|(package, tool)| {
                    let path = built(package, &tool);
                    (tool, path)
                })
                .collect();
            runs.push((script, built(script.package, script.name()), tools));
        }

        let context_standards = cabin_build::requested_standards_of(&context_graph);
        let target = plan_target_context(prepared, selected.cloned(), check, &outputs[0]);
        let (graph, target_standards) = match target {
            Ok(mut graph) => {
                let standards = cabin_build::requested_standards_of(&graph);
                graph.append(context_graph);
                (graph, standards)
            }
            // A target whose every source a script generates plans only
            // once that script has run.
            Err(error)
                if matches!(
                    error.downcast_ref(),
                    Some(cabin_build::BuildError::EmptyTargetSources(_))
                ) =>
            {
                (context_graph, cabin_build::RequestedStandards::default())
            }
            Err(error) => return Err(error),
        };
        let validation = prepared.validate_plan(
            &graph,
            &target_standards,
            Some((context, context_standards)),
        );
        let validation = validation.and_then(|()| Ok(headers?));
        // Keep compatibility diagnostics first. On success, the final
        // plan reports ignored edges once for the whole command.
        let violations = &graph.standard_compat_violations;
        if validation.is_err() || violations.iter().any(|violation| !violation.ignored) {
            super::standard_compat::report(
                violations,
                color,
                reporter.verbosity(),
                &prepared.lockfile_pinned,
            )?;
        }
        validation?;
        let request = prepared.ninja_request(&graph, jobs, reporter);
        if locks.is_none() {
            locks = Some(ninja::lock(&request)?);
        }
        let targets: Vec<&Utf8Path> = runs
            .iter()
            .flat_map(|(_, executable, tools)| {
                std::iter::once(executable).chain(tools.iter().map(|(_, tool)| tool))
            })
            .map(Utf8PathBuf::as_path)
            .collect();
        ninja::build_targets(&request, index, &targets).with_context(|| {
            let scripts: Vec<String> = (step.iter())
                .map(|script| {
                    let package = &prepared.graph.packages[script.package].package;
                    format!("{} of package `{}`", script.source, package.name.as_str())
                })
                .collect();
            format!("while building the build script {}", scripts.join(" or "))
        })?;
        let inherited = compiler_environment(&request);
        let empty = std::collections::BTreeSet::new();
        for (script, executable, tools) in &runs {
            let package = &prepared.graph.packages[script.package];
            let name = package.package.name.as_str();
            let (features, detection, platform) = side(script);
            // One answer serves both contexts where they share an SDK.
            let apart = script.build_context && !shared_sdk;
            let (toolchain, identity) = toolchains[usize::from(apart)].get_or_insert_with(|| {
                let toolchain = cabin_toolchain::build_script_toolchain(
                    detection,
                    prepared.sysroot.as_ref().filter(|_| !apart),
                    &cabin_toolchain::ProcessRunner,
                );
                (toolchain, detection.build_identity().to_string())
            });
            // What the compilers say they build for, but for the target
            // units of a `--target` build, whose compilers build what it
            // names.  A build without `--target` may run compilers for
            // another machine than Cabin's, as an x64 MSVC prompt on an
            // ARM machine does.
            let banner = detection.lead().identity.target.as_deref();
            let banner =
                banner.and_then(|triple| cabin_core::TargetPlatform::from_triple(triple).ok());
            let machine = match &banner {
                Some(banner) if script.build_context || !context.cross => &banner.arch,
                _ => &platform.arch,
            };
            let dir = cabin_build::layout::package_dir(
                &profile_dir,
                script.build_context,
                &package.package.name,
            )
            .join(cabin_build::layout::BUILD_SCRIPT_DIR);
            let run = cabin_build_script::Script {
                package: &package.package,
                registry: package.kind == cabin_workspace::PackageKind::Registry,
                features: features.get(&script.package).unwrap_or(&empty),
                root: utf8(&package.manifest_dir)?,
                build_dir: build_root,
                dir: utf8(&dir)?,
                executable,
                profile: prepared.profile.name.as_str(),
                platform,
                msvc: cabin_build::Dialect::from_compiler_kind(detection.lead().identity.kind)
                    == cabin_build::Dialect::Msvc,
                machine,
                toolchain,
                toolchain_identity: identity,
                tools,
                inherited: &inherited,
            };
            let mut report = if let Some(report) = cabin_build_script::load(&run) {
                report
            } else {
                reporter.status("Running", format_args!("{} of {name}", script.name()));
                cabin_build_script::run(&run)
                    .with_context(|| format!("{} of package `{name}`", script.name()))?
            };
            // Asked on every command, of the pkg-config the command runs
            // with: a result that still holds says which modules, not what
            // they gave.
            for (target, output) in &mut report {
                if output.pkg_config.is_empty() {
                    continue;
                }
                if script.build_context && context.cross {
                    anyhow::bail!(
                        "{} of package `{name}`: `{target}` cannot come from pkg-config for a \
                         build dependency of a build for {}, whose pkg-config describes that \
                         platform's libraries, not the build machine's",
                        script.name(),
                        prepared.platform.target,
                    );
                }
                output.provided = super::pkg_config::probe_reported(&output.pkg_config, platform)
                    .with_context(|| {
                    format!(
                        "{} of package `{name}`: `{target}` comes from pkg-config",
                        script.name()
                    )
                })?;
            }
            report.insert(script.name().to_owned(), BuildScriptOutput::default());
            outputs[usize::from(script.build_context)].extend(
                report
                    .into_iter()
                    .map(|(target, output)| ((script.package, target), output)),
            );
        }
    }
    Ok((outputs, locks))
}

/// Cabin's own environment with [`ninja::msvc_overlay`] over it, so that
/// the compilers a script starts find the same MSVC headers and libraries
/// as the build's.  A script gets only what
/// [`cabin_env::build_script_env`] passes on of it.  Windows matches a
/// variable's name in any case.
fn compiler_environment(request: &ninja::NinjaInvocationRequest<'_>) -> Vec<(OsString, OsString)> {
    let overlay = ninja::msvc_overlay(request);
    std::env::vars_os()
        .filter(|(name, _)| {
            overlay
                .iter()
                .all(|(set, _)| !set.eq_ignore_ascii_case(name))
        })
        .chain(overlay.iter().cloned())
        .collect()
}

fn utf8(path: &std::path::Path) -> Result<&Utf8Path> {
    Ok(path.try_into()?)
}
