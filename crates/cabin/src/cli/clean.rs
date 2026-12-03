use super::{
    BTreeMap, BTreeSet, CleanArgs, PathBuf, Reporter, Result, build_workspace_selection,
    profile_selection_from_flags, resolve_invocation_manifest, workspace_profile_definitions,
};

pub(super) fn clean(args: &CleanArgs, reporter: Reporter) -> Result<()> {
    use cabin_build::clean::{CleanRequest, CleanScope, execute_clean, plan_clean};

    // Manifest discovery, build-dir resolution, and profile
    // selection share helpers with `cabin build` so the user
    // sees the same precedence rules across both commands.
    let manifest_path = resolve_invocation_manifest(args.manifest_path.as_deref())?;
    let graph = cabin_workspace::load_workspace(&manifest_path)?;
    let effective_config = crate::cli::config::load_effective_config(&graph)?;

    let build_dir = super::config::resolve_build_dir(args.build_dir.as_deref(), &effective_config)?;
    let package_roots: Vec<PathBuf> = graph
        .packages
        .iter()
        .map(|pkg| pkg.manifest_dir.clone())
        .collect();
    let protected_source_paths = clean_protected_source_paths(&graph);

    if args.gc {
        let mut policy = crate::cli::gc::GcSettings::from_config(&effective_config).policy;
        if let Some(max_age) = args.max_age {
            policy.max_age = max_age;
        }
        if let Some(max_size) = args.max_size {
            policy.max_size = Some(max_size);
        }
        return crate::cli::gc::clean_gc(
            &cabin_build::gc::CollectRequest {
                build_dir: &build_dir,
                workspace_root: &graph.root_dir,
                package_roots: &package_roots,
                protected_source_paths: &protected_source_paths,
                policy,
                dry_run: args.dry_run,
                time_limit: None,
            },
            reporter,
        );
    }

    let workspace_selection = build_workspace_selection(&args.workspace_selection);
    let resolved_selection =
        cabin_workspace::resolve_package_selection(&graph, &workspace_selection)?;
    let selected_explicitly = !args.workspace_selection.package.is_empty()
        || !args.workspace_selection.exclude.is_empty();

    let profile_selection =
        profile_selection_from_flags(args.profile.as_deref(), args.release, &effective_config)?;
    let manifest_profiles = workspace_profile_definitions(&graph);
    let resolved_profile = cabin_core::resolve_profile(&profile_selection, &manifest_profiles)?;
    let profile_was_chosen = args.profile.is_some() || args.release;

    let scope = if selected_explicitly {
        let packages: Vec<cabin_core::PackageName> = resolved_selection
            .packages
            .iter()
            .map(|&idx| graph.packages[idx].package.name.clone())
            .collect();
        // `packages/<bare>` doubles as the scope directory of every
        // `<bare>/<name>` package, and removal is recursive: refuse
        // to clean a bare package whose name is also a scope in this
        // workspace, instead of silently deleting scoped outputs
        // that were never selected.  (Scoped residue from graphs no
        // longer loaded is out of reach of this check; cleaning the
        // profile or the whole build dir always works.)
        for pkg in &packages {
            if pkg.is_scoped() {
                continue;
            }
            if let Some(scoped) = graph
                .packages
                .iter()
                .find(|p| p.package.name.scope() == Some(pkg.as_str()))
            {
                anyhow::bail!(
                    "cannot clean package `{}`: its build directory `packages/{}` also holds \
                     the output of scoped package `{}`; clean the scoped package directly, or \
                     use `--profile` / no selection to clean a whole tree",
                    pkg.as_str(),
                    pkg.as_str(),
                    scoped.package.name.as_str(),
                );
            }
        }
        let profiles = if profile_was_chosen {
            vec![resolved_profile.name]
        } else {
            known_profile_names(&manifest_profiles)
        };
        CleanScope::Packages { profiles, packages }
    } else if profile_was_chosen {
        CleanScope::Profile(resolved_profile.name)
    } else {
        CleanScope::Whole
    };

    let request = CleanRequest {
        build_dir: &build_dir,
        workspace_root: &graph.root_dir,
        package_roots: &package_roots,
        protected_source_paths: &protected_source_paths,
        scope,
        target: args.target.as_ref(),
    };
    // Not even a dry run touches a build directory another workspace
    // owns, or one with subdirectories but no owner record.  The safety
    // guards come first: a workspace or source directory holds no record
    // either, and their refusal names what is wrong with it.  Planning
    // comes after, since its advice assumes the outputs are Cabin's.
    cabin_build::clean::validate_safe_build_dir(
        &build_dir,
        &graph.root_dir,
        &package_roots,
        &protected_source_paths,
    )
    .map_err(|err| anyhow::anyhow!(err.to_string()))?;
    cabin_build::owner::owner(&build_dir, &graph.root_dir)?;
    let mut plan = plan_clean(&request).map_err(|err| anyhow::anyhow!(err.to_string()))?;
    // Wait for commands using the outputs, then plan again: the tree may
    // have changed meanwhile.  Planning first keeps the lock file out of
    // a directory the safety checks refuse.
    let _lock = if args.dry_run || plan.removals.is_empty() {
        None
    } else {
        let lock = crate::cli::gc::lock_exclusive(&build_dir, &graph.root_dir, reporter)?;
        plan = plan_clean(&request).map_err(|err| anyhow::anyhow!(err.to_string()))?;
        Some(lock)
    };

    if plan.removals.is_empty() {
        if args.dry_run {
            reporter.status(
                "Removed",
                format_args!("nothing under {} (dry-run)", build_dir.display()),
            );
        } else if build_dir.exists() {
            reporter.status(
                "Removed",
                format_args!("nothing under {}", build_dir.display()),
            );
        } else {
            reporter.status(
                "Removed",
                format_args!(
                    "nothing under {} (build directory does not exist)",
                    build_dir.display()
                ),
            );
        }
        return Ok(());
    }

    if args.dry_run {
        reporter.status(
            "Removed",
            format_args!(
                "{} path{} under {} (dry-run; re-run without --dry-run to apply)",
                plan.removals.len(),
                crate::plural(plan.removals.len()),
                build_dir.display(),
            ),
        );
        print_plan_paths(&plan, reporter);
        return Ok(());
    }

    let report = execute_clean(&plan).map_err(|err| anyhow::anyhow!(err.to_string()))?;
    reporter.status(
        "Removed",
        format_args!(
            "{} path{} under {}",
            report.removed.len(),
            crate::plural(report.removed.len()),
            build_dir.display()
        ),
    );
    Ok(())
}

pub(super) fn clean_protected_source_paths(graph: &cabin_workspace::PackageGraph) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for pkg in &graph.packages {
        for target in &pkg.package.targets {
            paths.extend(
                target
                    .declared_sources()
                    .chain(target.pch.headers())
                    .map(|source| pkg.manifest_dir.join(source)),
            );
            paths.extend(
                target
                    .include_dirs
                    .iter()
                    .map(|include_dir| pkg.manifest_dir.join(include_dir)),
            );
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

pub(super) fn print_plan_paths(plan: &cabin_build::clean::CleanPlan, reporter: Reporter) {
    for path in &plan.removals {
        reporter.note(format_args!("  {}", path.display()));
    }
}

/// Names of every profile this workspace knows about: the two
/// built-ins (`dev`, `release`) plus every user-declared
/// `[profile.<name>]` table on the workspace root manifest.
/// The set is sorted and deduplicated so the resulting clean
/// scope is stable across invocations.
pub(super) fn known_profile_names(
    manifest_profiles: &BTreeMap<cabin_core::ProfileName, cabin_core::ProfileDefinition>,
) -> Vec<cabin_core::ProfileName> {
    let mut out: BTreeSet<cabin_core::ProfileName> = BTreeSet::new();
    for builtin in cabin_core::BuiltinProfile::all() {
        out.insert(cabin_core::ProfileName::builtin(builtin));
    }
    for name in manifest_profiles.keys() {
        out.insert(name.clone());
    }
    out.into_iter().collect()
}
