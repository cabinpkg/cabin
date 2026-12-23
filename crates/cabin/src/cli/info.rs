//! `cabin info` - show one package: a local one from its manifest, a
//! registry one from its index entry.  Nothing is downloaded beyond
//! that entry.
//!
//! Which source answers - the workspace, the lockfile or the index -
//! rests on what those hold and on the flags, and which version on
//! semver's order and matching.  Verus has no model of any of them;
//! `tests/cli/info_cmd.rs` covers each choice.

use std::fmt::Write as _;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use cabin_core::{
    DependencySource, Features, PackageName, Requirement, StandardsMetadata, escape_control_chars,
};
use cabin_workspace::selection::{PackageSelection, SelectionMode};
use clap::Args;
use semver::VersionReq;

use crate::cli::term_verbosity::Reporter;

#[derive(Debug, Args)]
pub(crate) struct InfoArgs {
    /// Package to show: `<scope>/<name>`, or the name of a local
    /// package.  `@<VERSION>` picks a version, and may leave out its
    /// last parts (`fmtlib/fmt@10.2`).
    #[arg(value_name = "SPEC")]
    pub package: String,

    /// Path to the cabin.toml manifest whose workspace and
    /// `cabin.lock` are consulted first.  Defaults to the manifest
    /// discovered from the current directory, if any.
    #[arg(long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Path to a directory containing the local JSON package index.
    /// Overrides the `[registry]` config setting and the default
    /// registry.  Mutually exclusive with `--index-url`.
    #[arg(long, value_name = "PATH")]
    pub index_path: Option<PathBuf>,

    /// Sparse HTTP index URL to read package metadata from.
    /// Mutually exclusive with `--index-path`.
    #[arg(long, value_name = "URL")]
    pub index_url: Option<String>,

    /// Forbid network access: only a local package or a local index
    /// can be shown.
    #[arg(long)]
    pub offline: bool,
}

/// What is shown of a package, wherever it comes from.
struct Details<'a> {
    name: &'a PackageName,
    version: &'a semver::Version,
    /// What sets the version apart, then where it was read.
    notes: Vec<String>,
    license: Option<&'a str>,
    upstream: Option<&'a str>,
    libraries: &'a StandardsMetadata,
    features: &'a Features,
}

pub(crate) fn info(args: &InfoArgs, reporter: Reporter) -> Result<()> {
    let offline = crate::cli::config::effective_offline(args.offline)?;
    let (name, version) = super::add::split_dep_spec(&args.package);
    let name = PackageName::new(name)
        .map_err(|err| anyhow::anyhow!("invalid package name `{name}`: {err}"))?;
    let wanted = version
        .map(|version| {
            // `=1.2` is every 1.2.z.  A comma would add another condition.
            VersionReq::parse(&format!("={version}"))
                .ok()
                .filter(|wanted| wanted.comparators.len() == 1)
                .with_context(|| {
                    format!("invalid version `{version}`: expected one like `1.2.3` or `1.2`")
                })
        })
        .transpose()?;

    let manifest = super::resolve_invocation_manifest(args.manifest_path.as_deref())?;
    // Below a package its configuration decides which registry may learn
    // the name.  Without it, fail as other commands do there.
    let in_package = std::env::current_dir()?
        .ancestors()
        .any(|dir| dir.join(super::MANIFEST_FILENAME).is_file());
    let workspace = if args.manifest_path.is_some() || in_package {
        let mut workspace = super::workspace_prep::load_workspace_and_patches(&manifest, false)?;
        if workspace.graph.index_of(name.as_str()).is_none() {
            // The path dependencies of tests are local too.  Commands run
            // while one of those does not load, so that is an error only
            // for a name a package declares.  Until it loads, what the
            // others depend on by path is not known to be local.
            let declared = workspace
                .graph
                .packages
                .iter()
                .flat_map(|loaded| &loaded.package.dependencies)
                .any(|dep| dep.name == name && matches!(dep.source, DependencySource::Path(_)));
            let all = PackageSelection {
                mode: SelectionMode::WholeWorkspace,
                exclude: Vec::new(),
            };
            match super::workspace_prep::probe_workspace(
                &manifest,
                workspace.graph.clone(),
                &all,
                &workspace.active_patches.workspace_sources(),
                true,
            ) {
                Ok((graph, _)) => workspace.graph = graph,
                Err(err) if declared => return Err(err),
                Err(_) => {}
            }
        }
        Some(workspace)
    } else {
        None
    };
    let local = workspace.as_ref().and_then(|workspace| {
        let idx = workspace.graph.index_of(name.as_str())?;
        Some(&workspace.graph.packages[idx])
    });
    // An index named on the command line is the one asked about, unless
    // it cannot hold the name.
    let index_named = args.index_path.is_some() || args.index_url.is_some();
    if let Some(local) = local.filter(|_| !index_named || !name.is_scoped()) {
        let package = &local.package;
        if wanted
            .as_ref()
            .is_none_or(|wanted| wanted.matches(&package.version))
        {
            print(&Details {
                name: &name,
                version: &package.version,
                notes: vec![format!("from {}", local.manifest_dir.display())],
                license: package
                    .license
                    .as_ref()
                    .map(cabin_core::LicenseExpression::as_str),
                upstream: package.upstream.as_ref().map(|it| it.url().as_str()),
                libraries: &StandardsMetadata::from_package(package),
                features: &package.features,
            });
            return Ok(());
        }
        if !name.is_scoped() {
            bail!(
                "the local package `{}` is version {}, not {}",
                name.as_str(),
                package.version,
                version.unwrap_or_default()
            );
        }
    }
    if !name.is_scoped() {
        bail!(
            "no local package is named `{}`, and registry packages are named `<scope>/<name>`",
            name.as_str()
        );
    }

    let locked = match (&workspace, &wanted) {
        (Some(_), None) => {
            super::resolve::read_optional_lockfile(&super::resolve::lockfile_path_for(&manifest))?
                .and_then(|lockfile| lockfile.packages.into_iter().find(|p| p.name == name))
                .map(|package| (package.version, package.checksum))
        }
        _ => None,
    };
    let config = match workspace {
        Some(workspace) => workspace.effective_config,
        None => crate::cli::config::load_user_config()?,
    };
    let (index, entry) = super::resolve::read_index_entry(
        &name,
        args.index_path.as_deref(),
        args.index_url.as_deref(),
        offline,
        &config,
        reporter,
    )?;
    let name = name.as_str();
    let entry = entry.with_context(|| format!("`{name}` is not in {index}"))?;
    let latest = entry.latest();
    let (version, meta) = if let Some((locked, checksum)) = &locked {
        entry
            .versions
            .get_key_value(locked)
            .filter(|(_, meta)| {
                let mut listed = meta.revisions.values().map(|revision| &revision.checksum);
                checksum.as_ref().is_none_or(|locked| listed.any(|it| it == locked))
            })
            .with_context(|| format!("{index} does not have the version {locked} of `{name}` that cabin.lock selects; name another with `{name}@<VERSION>`"))?
    } else if let Some(wanted) = &wanted {
        entry
            .versions
            .iter()
            .filter(|(version, _)| wanted.matches(version))
            .max_by_key(|(version, meta)| (!meta.yanked, *version))
            .with_context(|| {
                let version = version.unwrap_or_default();
                format!("`{name}` has no version {version} in {index}")
            })?
    } else {
        latest.with_context(|| format!("{index} has no version of `{name}` that is not yanked"))?
    };
    let mut meta = meta.clone();
    if let Some((_, Some(checksum))) = &locked {
        meta.select_revision(checksum);
    }
    let mut notes = Vec::new();
    if locked.is_some() {
        notes.push("locked".to_owned());
    }
    if meta.yanked {
        notes.push("yanked".to_owned());
    }
    if let Some((latest, _)) = latest
        && latest != version
    {
        notes.push(format!("latest {latest}"));
    }
    notes.push(format!("from {index}"));
    print(&Details {
        name: &entry.name,
        version,
        notes,
        license: Some(&meta.license),
        upstream: meta
            .upstream
            .as_ref()
            .map(|upstream| upstream.url().as_str()),
        libraries: &meta.standards,
        features: &meta.features,
    });
    Ok(())
}

fn print(package: &Details<'_>) {
    let line = |text: &str| println!("{}", escape_control_chars(text));
    line(package.name.as_str());
    line(&format!(
        "version: {} ({})",
        package.version,
        package.notes.join(", ")
    ));
    if let Some(license) = package.license {
        line(&format!("license: {license}"));
    }
    if let Some(upstream) = package.upstream {
        line(&format!("upstream: {upstream}"));
    }
    if !package.libraries.is_empty() {
        line("libraries:");
        for (target, row) in &package.libraries.targets {
            let standards = [
                standard("interface-c-standard", &row.interface_c),
                standard("interface-cxx-standard", &row.interface_cxx),
            ];
            let standards: Vec<String> = standards.into_iter().flatten().collect();
            let mut text = format!("  {target}");
            if !standards.is_empty() {
                let _ = write!(text, " ({})", standards.join(", "));
            }
            line(&text);
        }
    }
    let Features { default, features } = package.features;
    if !default.is_empty() || !features.is_empty() {
        line("features:");
        if !default.is_empty() {
            line(&format!("  default = [{}]", default.join(", ")));
        }
        for (feature, enables) in features {
            line(&format!("  {feature} = [{}]", enables.join(", ")));
        }
    }
}

/// `field: requirement`, or nothing for a language left unconstrained.
fn standard<S: Copy>(field: &str, requirement: &Requirement<S>) -> Option<String>
where
    Requirement<S>: std::fmt::Display,
{
    (!matches!(requirement, Requirement::Unconstrained)).then(|| format!("{field}: {requirement}"))
}
