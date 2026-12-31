//! Glue layer for `cabin install` and `cabin uninstall`.
//!
//! `cabin install` builds one package's `executable` targets, or the
//! libraries `--lib` names, with the pipeline `cabin build` runs - the
//! same planner, the same confinement of build scripts - in a
//! temporary build directory of its own, and hands the built files to
//! `cabin-install`, which owns what an install root holds and how it
//! changes.  Two things differ from a build: only
//! the user's configuration files are read, and the lockfile is read
//! but never written.  A registry package is built as the one
//! dependency of a package written into that temporary directory, so
//! it is fetched, verified, and built as any registry dependency is.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use camino::Utf8PathBuf;
use clap::Args;
use clap_complete::Shell;

use cabin_build::{BuildAction, BuildGraph, ManifestTargetSelector};
use cabin_core::{BuiltinProfile, TargetKind};
use cabin_install::{Dependency, Root, Source, Toolchain};
use cabin_manifest::edit::{self, DepTable, NewDependency};
use cabin_workspace::PackageKind;
use vstd::prelude::*;

use crate::cli::build_prep::{
    DevActivation, PreparedWorkspace, WorkspacePipelineArgs, build_prepared, prepare_workspace,
};
use crate::cli::term_verbosity::Reporter;
use crate::cli::{ToolchainSelectionArgs, WorkspaceSelectionArgs};

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("what").required(true).args(["package", "path", "list"])))]
pub(crate) struct InstallArgs {
    /// Install this package from the registry: `<scope>/<name>`, or
    /// `<scope>/<name>@<req>` for the newest version the requirement
    /// allows.
    #[arg(value_name = "PACKAGE", conflicts_with_all = ["locked", "all_features"])]
    pub package: Option<String>,

    /// Install the package in this directory.
    #[arg(long, value_name = "DIR")]
    pub path: Option<PathBuf>,

    /// Install only the named `executable` target.  Repeat the flag
    /// to install several.
    #[arg(long = "bin", value_name = "NAME")]
    pub bin: Vec<String>,

    /// Install the named `library`, `shared-library`, or `header-only`
    /// target for builds outside Cabin: its file and those of the
    /// libraries it depends on into `lib` (a DLL into `bin`), and its
    /// headers into `include`. `CMake` rebuilds public C++ modules from
    /// the installed sources. Repeat the flag to install several.
    /// Without `--bin`, no executable is installed.
    #[arg(long = "lib", value_name = "NAME")]
    pub lib: Vec<String>,

    /// Install into `<DIR>` instead of `.cabin` in the home
    /// directory.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,

    /// List the installed packages and their files, headers aside.
    #[arg(long)]
    pub list: bool,

    /// Build profile (`dev`, `release`, or with `--path` any custom
    /// profile declared in `[profile.<name>]`).  Defaults to `release`.
    #[arg(long, value_name = "NAME")]
    pub profile: Option<String>,

    /// Enable named features.
    #[arg(short = 'F', long, value_name = "FEATURES")]
    pub features: Vec<String>,

    /// Enable every declared feature.
    #[arg(long)]
    pub all_features: bool,

    /// Disable default features.
    #[arg(long)]
    pub no_default_features: bool,

    /// Take every dependency version from `cabin.lock`, and fail when
    /// it cannot supply one.
    #[arg(long)]
    pub locked: bool,

    /// Forbid network access.
    #[arg(long)]
    pub offline: bool,

    /// Replace files in the way: another package's executables, and
    /// files Cabin did not install.
    #[arg(short = 'f', long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub(crate) struct UninstallArgs {
    /// The installed package to remove.
    #[arg(value_name = "PACKAGE")]
    pub package: String,

    /// Remove only the named executable.  Repeat the flag to remove
    /// several.
    #[arg(long = "bin", value_name = "NAME")]
    pub bin: Vec<String>,

    /// Uninstall from `<DIR>` instead of `.cabin` in the home
    /// directory.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
}

verus! {

/// Whether to refuse the chosen profile: a registry package is built as
/// a dependency, where the profiles its manifest defines do not apply.
fn refuses_profile(registry: bool, builtin: bool) -> (refuses: bool)
    ensures
        refuses == (registry && !builtin),
{
    registry && !builtin
}

} // verus!

pub(crate) fn install(
    args: &InstallArgs,
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<()> {
    let root = root(args.root.as_deref())?;
    if args.list {
        return list(&root);
    }
    if let Some(profile) = &args.profile
        && refuses_profile(
            args.package.is_some(),
            BuiltinProfile::from_name(profile).is_some(),
        )
    {
        return Err(cabin_install::Error::Profile(profile.clone()).into());
    }
    // Dropped, and so deleted, after everything that holds a file in it.
    let scratch = tempfile::Builder::new()
        .prefix("cabin-install-")
        .tempdir()
        .context("failed to create a temporary build directory")?;
    // One spelling, so the files a build writes match the build directory.
    let scratch_dir = cabin_fs::canonicalize(scratch.path())?;
    // The registry package to install, when one is named.  Its
    // features ride on the edge to it.
    let registry = args
        .package
        .as_deref()
        .map(|spec| write_dependent(&scratch_dir, spec, args))
        .transpose()?;
    let (manifest_path, selected, build_dir, features) = if registry.is_some() {
        (
            scratch_dir.join("cabin.toml"),
            DEPENDENT.to_owned(),
            scratch_dir.join("build"),
            &[][..],
        )
    } else {
        let dir = args.path.as_deref().expect("clap requires one of them");
        // Canonical, so the walk to a workspace root visits the
        // directory's real ancestors.
        let dir = cabin_fs::canonicalize(dir)
            .with_context(|| format!("cannot find the package directory {}", dir.display()))?;
        let package_manifest = dir.join("cabin.toml");
        let Some(package) = cabin_manifest::load_manifest(&package_manifest)?.package else {
            bail!(
                "{} declares no package to install",
                package_manifest.display()
            );
        };
        // A workspace member is built as its workspace builds it: with
        // what it inherits, and the workspace's lockfile.
        let manifest_path = cabin_workspace::discover_manifest(&dir)?
            .map_or(package_manifest, |found| found.manifest_path);
        (
            manifest_path,
            package.name.as_str().to_owned(),
            scratch_dir.clone(),
            &args.features[..],
        )
    };
    let prepared = prepare_workspace(
        &WorkspacePipelineArgs {
            manifest_path: Some(&manifest_path),
            offline: args.offline,
            cache_dir: None,
            build_dir: Some(&build_dir),
            locked: args.locked,
            frozen: false,
            no_patches: false,
            features,
            all_features: args.all_features,
            no_default_features: registry.is_none() && args.no_default_features,
            index_path: None,
            index_url: None,
            profile: Some(args.profile.as_deref().unwrap_or("release")),
            release: false,
            workspace_selection: &WorkspaceSelectionArgs {
                package: vec![selected],
                ..WorkspaceSelectionArgs::default()
            },
            toolchain: &ToolchainSelectionArgs::default(),
            dev: DevActivation::Disabled,
            build_context: true,
            install: true,
        },
        reporter,
    )?;
    let index = match &registry {
        Some(name) => {
            let index = prepared
                .graph
                .index_of(name)
                .expect("resolution gave the dependent its dependency");
            // Built as a dependency, it would lose them silently.
            let package = &prepared.graph.packages[index];
            cabin_workspace::reject_root_only_tables(&package.package, &package.manifest_path)?;
            index
        }
        None => prepared.resolved_selection.packages[0],
    };
    let package = &prepared.graph.packages[index];
    let name = package.package.name.as_str();
    let libraries = named_targets(
        &package.package,
        "--lib",
        &args.lib,
        TargetKind::is_library_like,
        "a `library`, `shared-library`, or `header-only` target installs with its headers",
    )?;
    let targets = if libraries.is_empty() || !args.bin.is_empty() {
        executables(&prepared, index, &args.bin)?
    } else {
        Vec::new()
    };
    let jobs = crate::cli::config::resolve_build_jobs(None, &prepared.effective_config)?;
    let (plan_graph, built) = build_prepared(
        &prepared,
        Some(
            targets
                .iter()
                .chain(&libraries)
                .map(|target| ManifestTargetSelector {
                    package: Some(name.to_owned()),
                    name: target.clone(),
                })
                .collect(),
        ),
        false,
        color,
        jobs,
        reporter,
    )?;
    let dependencies = dependencies(&prepared, &plan_graph, index)?;
    report_resolution(&dependencies, &manifest_path, reporter);
    let mut files = Vec::new();
    let mut built_libraries = Vec::new();
    // What a link wrote of all that is installed: the programs, and
    // the `shared-library` targets they and the libraries load.
    let mut programs = Vec::new();
    let mut shared = Vec::new();
    for target in &targets {
        let output = plan_graph
            .target_outputs
            .get(&(name.to_owned(), target.clone()))
            .with_context(|| format!("the build produced no executable for `{name}:{target}`"))?;
        let file_name = output.file_name().expect("an executable has a file name");
        files.push((format!("bin/{file_name}"), output.as_std_path().to_owned()));
        programs.push(output);
        let loaded = plan_graph
            .shared_libraries
            .get(&(name.to_owned(), target.clone()));
        let loaded = loaded.map_or(&[][..], Vec::as_slice);
        built_libraries.extend_from_slice(loaded);
        shared.extend(loaded);
    }
    let exports: Vec<_> = libraries
        .iter()
        .map(|library| {
            let export = plan_graph.exports.get(&(name.to_owned(), library.clone()));
            (
                library.as_str(),
                export.expect("the plan exports each selected library"),
            )
        })
        .collect();
    let mut include_dirs = Vec::new();
    for (_, export) in &exports {
        built_libraries.extend_from_slice(&export.libraries);
        built_libraries.extend_from_slice(&export.shared_libraries);
        shared.extend(&export.shared_libraries);
        include_dirs.extend_from_slice(&export.include_dirs);
    }
    let build_dir = cabin_fs::canonicalize_or_input(&prepared.build_root);
    let runtime_libraries = runtime_libraries(&plan_graph, &programs, &shared, &build_dir)?;
    let mut installed = cabin_install::library::files(&built_libraries, &include_dirs)?;
    let roots = prepared
        .graph
        .packages
        .iter()
        .map(|p| (p.manifest_dir.as_path(), format!("deps/{}", p.package.name)))
        .chain([(build_dir.as_path(), "build".to_owned())])
        .collect::<Vec<_>>();
    let request = prepared.ninja_request(&plan_graph, jobs, reporter);
    let exported = cabin_install::modules::collect(
        exports,
        &plan_graph.actions,
        &roots,
        &mut installed,
        &|scan, list| super::ninja::rescan(&request, scan, list),
    )?;
    files.extend(installed.paths);
    let headers = files.iter().any(|(path, _)| path.starts_with("include/"));
    let metadata = cabin_install::metadata::files(
        &package.package.name,
        &package.package.version,
        &exported,
        headers,
    )?;
    for (i, (path, text)) in metadata.into_iter().enumerate() {
        let written = scratch.path().join(format!("metadata-{i}"));
        std::fs::write(&written, text)
            .with_context(|| format!("failed to write {}", written.display()))?;
        files.push((path, written));
    }

    let identity = &prepared.detection_report.lead().identity;
    let record = cabin_install::Package {
        name: name.to_owned(),
        version: package.package.version.to_string(),
        source: source(&prepared, index)?,
        features: prepared
            .enabled_features
            .get(&index)
            .map_or_default(|features| features.iter().cloned().collect()),
        profile: prepared.profile.name.as_str().to_owned(),
        toolchain: Toolchain {
            compiler: identity.kind.as_key().to_owned(),
            version: identity.version.as_ref().map(|version| version.raw.clone()),
        },
        dependencies,
        runtime_libraries,
        files: Vec::new(),
    };
    let shown = format!("{name} v{} ({})", record.version, shown(&record.source));
    let done = match root.install(record, &files, args.force, wait_message(reporter, &root)) {
        Err(err @ cabin_install::Error::Collision { .. }) => {
            bail!("{err}\npass `--force` to replace what is in the way")
        }
        done => done?,
    };
    drop(built);

    let bin = root.bin();
    for (verb, names) in [
        ("Installing", &done.added),
        ("Replacing", &done.replaced),
        ("Removing", &done.removed),
    ] {
        for file in names {
            reporter.status(verb, format_args!("{}", root.dir().join(file).display()));
        }
    }
    for file in &done.left {
        reporter.warning(format_args!(
            "{} changed since Cabin installed it, so it stays; Cabin no longer tracks it",
            root.dir().join(file).display()
        ));
    }
    reporter.status("Installed", format_args!("{shown}"));
    if !targets.is_empty() && !on_path(&bin) {
        reporter.warning(format_args!("{}", path_hint(&bin)));
    }
    Ok(())
}

pub(crate) fn uninstall(args: &UninstallArgs, reporter: Reporter) -> Result<()> {
    let root = root(args.root.as_deref())?;
    // `--bin` names a target, as for `cabin install`: its file has the
    // suffix an executable has here.
    let bins: Vec<String> = args
        .bin
        .iter()
        .map(|name| format!("bin/{name}{}", std::env::consts::EXE_SUFFIX))
        .collect();
    let removed = match root.uninstall(&args.package, &bins, wait_message(reporter, &root)) {
        Err(err @ cabin_install::Error::Modified(_)) => {
            bail!("{err}\nnothing was removed: delete or restore it, then run this again")
        }
        removed => removed?,
    };
    for file in removed {
        reporter.status(
            "Removing",
            format_args!("{}", root.dir().join(file).display()),
        );
    }
    Ok(())
}

fn list(root: &Root) -> Result<()> {
    for package in root.packages()? {
        let source = shown(&package.source);
        // The record is a file: nothing in it reaches the terminal raw.
        let header = format!("{} v{} ({source}):", package.name, package.version);
        outln!("{}", cabin_core::escape_control_chars(&header))?;
        for file in &package.files {
            // An executable by its name, as `--bin` takes it.
            let shown = file.path.strip_prefix("bin/").unwrap_or(&file.path);
            let interface = cabin_core::is_module_source(camino::Utf8Path::new(shown));
            if cabin_install::modules::listed(shown, interface) {
                outln!("    {}", cabin_core::escape_control_chars(shown))?;
            }
        }
    }
    Ok(())
}

/// Where a package came from, as the user is told: its directory, or
/// its archive's checksum.
fn shown(source: &Source) -> &str {
    match source {
        Source::Path(path) => path.as_str(),
        Source::Registry { checksum, .. } => checksum,
        Source::System => "system",
    }
}

/// The package that depends on the registry package to install.  A
/// published package's name has a scope, so none is this one.
const DEPENDENT: &str = "cabin-install";

/// Write into `dir` the manifest of [`DEPENDENT`], whose one dependency
/// is the registry package `spec` names, at the requirement after its
/// `@` as `cabin add` reads one, with the features `args` asks for.
/// Return that package's name.
fn write_dependent(dir: &Path, spec: &str, args: &InstallArgs) -> Result<String> {
    let (_, requirement) = crate::cli::add::split_dep_spec(spec);
    let name = crate::cli::add::dep_spec_name(spec)?;
    if !name.is_scoped() {
        let name = name.as_str();
        bail!(
            "registry packages are named `<scope>/<name>`, but `{name}` is a bare name; pass the \
             package's full scoped name, or use `cabin install --path <dir>` for a local package"
        );
    }
    let name = name.as_str();
    if let Some(requirement) = requirement {
        crate::cli::add::parse_req(name, requirement)?;
    }
    let mut doc = edit::parse_document(&format!(
        r#"[package]
name = "{DEPENDENT}"
version = "0.0.0"
"#
    ))?;
    edit::upsert_dependency(
        &mut doc,
        DepTable::Normal,
        &NewDependency {
            name: name.to_owned(),
            version: Some(requirement.unwrap_or("*").to_owned()),
            features: crate::cli::add::split_features(&args.features),
            default_features: args.no_default_features.then_some(false),
            ..NewDependency::default()
        },
    )?;
    crate::cli::manifest_edit::write_document(&dir.join("cabin.toml"), &doc.to_string())?;
    Ok(name.to_owned())
}

/// `--root`, else `.cabin` in the user's home directory.
fn root(flag: Option<&Path>) -> Result<Root> {
    let dir = match flag {
        Some(dir) => crate::cli::absolutise(dir)?,
        None => std::env::home_dir()
            .context("no home directory to install into: pass --root")?
            .join(".cabin"),
    };
    Ok(Root::new(dir))
}

fn wait_message(reporter: Reporter, root: &Root) -> impl FnOnce() {
    let bin = root.bin();
    move || {
        reporter.status(
            "Blocking",
            format_args!(
                "waiting for another command to finish with {}",
                bin.display()
            ),
        );
    }
}

/// The shared libraries that `programs` and `shared`, the libraries of
/// `shared-library` targets, load when they run that are not such
/// targets, so that nothing copies them.
fn runtime_libraries(
    plan: &BuildGraph,
    programs: &[&Utf8PathBuf],
    shared: &[&Utf8PathBuf],
    build_dir: &Path,
) -> Result<Vec<Utf8PathBuf>> {
    let mut found = BTreeSet::new();
    for action in &plan.actions {
        let BuildAction::Link(link) = action else {
            continue;
        };
        if !programs.contains(&&link.output) && !shared.contains(&&link.output) {
            continue;
        }
        for library in &link.inputs {
            if !cabin_build_script::loads_at_run_time(library.as_std_path()) {
                continue;
            }
            // A `shared-library` target's, in a directory of its own:
            // on Windows the link takes the import library beside it.
            if shared.iter().any(|file| file.parent() == library.parent()) {
                continue;
            }
            if cabin_fs::canonicalize_or_input(library.as_std_path()).starts_with(build_dir) {
                let linked = link.output.file_name().expect("a link writes a file");
                bail!(
                    "`{linked}` links the shared library {library}, which its build made: \
                     once installed it would look for it in the build directory, which does \
                     not outlast the installation"
                );
            }
            found.insert(library.clone());
        }
    }
    Ok(found.into_iter().collect())
}

/// The targets that `flag` names, sorted: each must be one of the
/// package's, of a kind that `accepts` takes, which `only` names.
///
/// Outside Verus, which has no model of [`cabin_core::Package`];
/// `bin_selects_the_executables_to_install` covers it.
fn named_targets(
    package: &cabin_core::Package,
    flag: &str,
    names: &[String],
    accepts: fn(TargetKind) -> bool,
    only: &str,
) -> Result<Vec<String>> {
    let package_name = package.name.as_str();
    for name in names {
        match package.targets.iter().find(|t| t.name.as_str() == name) {
            Some(target) if accepts(target.kind) => {}
            Some(target) => bail!(
                "{flag} `{name}` is a `{}` target of package `{package_name}`; only {only}",
                target.kind.as_str()
            ),
            None => bail!("{flag} `{name}` was not found in package `{package_name}`"),
        }
    }
    let mut names = names.to_vec();
    names.sort();
    names.dedup();
    Ok(names)
}

/// The targets to install: those `--bin` names, else every
/// `executable` of the package its enabled features allow.
fn executables(prepared: &PreparedWorkspace, index: usize, bins: &[String]) -> Result<Vec<String>> {
    let package = &prepared.graph.packages[index].package;
    if !bins.is_empty() {
        return named_targets(
            package,
            "--bin",
            bins,
            |kind| kind == TargetKind::Executable,
            "an `executable` installs",
        );
    }
    let none = std::collections::BTreeSet::new();
    let enabled = prepared.enabled_features.get(&index).unwrap_or(&none);
    let (ready, gated): (Vec<_>, Vec<_>) = package
        .targets
        .iter()
        .filter(|target| target.kind == TargetKind::Executable)
        .partition(|target| target.missing_required_features(enabled).is_empty());
    // With every executable behind a feature, the planner names the
    // features to enable.
    let chosen = if ready.is_empty() { gated } else { ready };
    if chosen.is_empty() {
        bail!(
            "package `{}` has no `executable` target to install",
            package.name.as_str()
        );
    }
    Ok(chosen
        .into_iter()
        .map(|target| target.name.as_str().to_owned())
        .collect())
}

/// Say where the versions of the registry dependencies came from.
fn report_resolution(dependencies: &[Dependency], manifest_path: &Path, reporter: Reporter) {
    let locked: Vec<bool> = dependencies
        .iter()
        .filter_map(|dependency| match dependency.source {
            Source::Registry { locked, .. } => Some(locked),
            Source::Path(_) | Source::System => None,
        })
        .collect();
    if locked.is_empty() {
        return;
    }
    let lockfile = crate::cli::lockfile_path_for(manifest_path);
    if lockfile.is_file() {
        reporter.status(
            "Resolved",
            format_args!(
                "registry dependencies: {}, {} at the versions {} names",
                locked.len(),
                locked.iter().filter(|locked| **locked).count(),
                lockfile.display()
            ),
        );
    } else {
        reporter.status(
            "Resolved",
            format_args!(
                "registry dependencies: {}, without a lockfile",
                locked.len()
            ),
        );
    }
}

/// Every package but `index` that `plan` has a target of, in either
/// context: a dependency no enabled feature or this platform asks for
/// is not one.
fn dependencies(
    prepared: &PreparedWorkspace,
    plan: &cabin_build::BuildGraph,
    index: usize,
) -> Result<Vec<Dependency>> {
    let mut out = Vec::new();
    for (dependency, package) in prepared.graph.packages.iter().enumerate() {
        let name = package.package.name.as_str().to_owned();
        let planned =
            plan.planned_packages.contains(&name) || plan.build_context_packages.contains(&name);
        if dependency == index || !planned {
            continue;
        }
        out.push(Dependency {
            name,
            version: package.package.version.to_string(),
            source: source(prepared, dependency)?,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Where the package at `index` came from.
fn source(prepared: &PreparedWorkspace, index: usize) -> Result<Source> {
    let package = &prepared.graph.packages[index];
    let key = (
        package.package.name.as_str().to_owned(),
        package.package.version.to_string(),
    );
    Ok(match package.kind {
        PackageKind::Local => path_source(&package.manifest_dir)?,
        PackageKind::Registry => match prepared.checksums.get(&key) {
            Some(checksum) => Source::Registry {
                checksum: checksum.clone(),
                locked: prepared.lockfile_pinned.contains(&key),
            },
            None => Source::System,
        },
    })
}

fn path_source(dir: &Path) -> Result<Source> {
    let dir = camino::Utf8PathBuf::try_from(dir.to_owned())
        .with_context(|| format!("{} is not valid UTF-8", dir.display()))?;
    Ok(Source::Path(dir))
}

/// Whether `bin` is a directory of `PATH`, whichever way either spells
/// it.  A relative entry names another directory after each `cd`, so it
/// is none.
///
/// This rests on `split_paths` and `canonicalize`, which Verus has no
/// model of, and assumes no link changes meanwhile;
/// `a_bin_directory_missing_from_path_gets_what_to_add` covers it.
fn on_path(bin: &Path) -> bool {
    let bin = cabin_fs::canonicalize_or_input(bin);
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path)
            .any(|dir| dir.is_absolute() && cabin_fs::canonicalize_or_input(&dir) == bin)
    })
}

/// How to put `bin` on `PATH`, for the warning that it is not there.
/// Cabin only says what to add: it never edits a startup file.
fn path_hint(bin: &Path) -> String {
    if cfg!(windows) {
        return windows_path_hint(bin);
    }
    let shell = std::env::var_os("SHELL").and_then(Shell::from_shell_path);
    // The line says `$HOME`, so the home it is under is that variable's
    // and not the account's.
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
    let config = match shell {
        Some(Shell::Zsh) => std::env::var_os("ZDOTDIR"),
        Some(Shell::Fish) => std::env::var_os("XDG_CONFIG_HOME"),
        _ => None,
    }
    .filter(|dir| !dir.is_empty());
    unix_path_hint(
        bin,
        home.as_deref().map(Path::new),
        shell,
        config.as_deref().map(Path::new),
    )
}

fn windows_path_hint(bin: &Path) -> String {
    let bin = bin.display();
    format!(
        r#"{bin} is not in your PATH.

To run installed programs from anywhere, add it to your user Path
variable: open "Edit environment variables for your account" from
the Start menu, edit Path, and add a new entry:

    {bin}

Then open a new terminal."#
    )
}

/// The line to add to the startup file of `shell`, the user's login
/// shell.  Any other shell, and a directory no line can name, get the
/// instruction without a line rather than a guess.  `config` is where
/// `ZDOTDIR` (zsh) or `XDG_CONFIG_HOME` (fish) moves that file.
fn unix_path_hint(
    bin: &Path,
    home: Option<&Path>,
    shell: Option<Shell>,
    config: Option<&Path>,
) -> String {
    // Under the home directory the line says `$HOME`, as the user
    // would write it.  A home of `/` is over every directory.
    let under_home = home
        .filter(|home| home.parent().is_some())
        .and_then(|home| bin.strip_prefix(home).ok());
    let (shown, prefix, rest) = match under_home {
        Some(rest) => (format!("~/{}", rest.display()), "$HOME/", rest),
        None => (bin.display().to_string(), "", bin),
    };
    let line = bin
        .to_str()
        // `PATH` cannot hold a `:`, and a directory the reporter would
        // escape is not the one the line would then name.
        .filter(|dir| !dir.contains(':') && cabin_core::escape_control_chars(dir) == *dir)
        .and(rest.to_str())
        .zip(shell)
        .and_then(|(dir, shell)| {
            // Inside double quotes, so `$HOME` expands: a backslash
            // goes before each character the shell reads there.
            let quoted = |special: &str| {
                let mut quoted = String::from(prefix);
                for c in dir.chars() {
                    if special.contains(c) {
                        quoted.push('\\');
                    }
                    quoted.push(c);
                }
                quoted
            };
            let export = || format!(r#"export PATH="{}:$PATH""#, quoted(r#"\"$`"#));
            let file = |moved: &str, default: &str| {
                config.map_or_else(
                    || default.to_owned(),
                    |dir| dir.join(moved).display().to_string(),
                )
            };
            match shell {
                Shell::Zsh => Some((file(".zshrc", "~/.zshrc"), export())),
                // A macOS terminal starts bash as a login shell, which
                // reads the first of these that exists and never
                // `~/.bashrc`.
                Shell::Bash if cfg!(target_os = "macos") => Some((
                    ["~/.bash_profile", "~/.bash_login", "~/.profile"]
                        .into_iter()
                        .find(|file| home.is_some_and(|home| home.join(&file[2..]).exists()))
                        .unwrap_or("~/.bash_profile")
                        .to_owned(),
                    export(),
                )),
                Shell::Bash => Some(("~/.bashrc".to_owned(), export())),
                Shell::Fish => Some((
                    file("fish/config.fish", "~/.config/fish/config.fish"),
                    format!(r#"fish_add_path "{}""#, quoted(r#"\"$"#)),
                )),
                _ => None,
            }
        });
    match line {
        Some((file, line)) => format!(
            r"{shown} is not in your PATH.

To run installed programs from anywhere, add the following
line to {file}:

    {line}

Then restart your shell."
        ),
        None => format!(
            r"{shown} is not in your PATH.

To run installed programs from anywhere, add that directory to
PATH in your shell's startup file."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unix(bin: &str, shell: Option<Shell>) -> String {
        unix_path_hint(Path::new(bin), Some(Path::new("/home/me")), shell, None)
    }

    #[test]
    fn the_default_root_gets_a_line_that_says_home() {
        assert_eq!(
            unix("/home/me/.cabin/bin", Some(Shell::Zsh)),
            r#"~/.cabin/bin is not in your PATH.

To run installed programs from anywhere, add the following
line to ~/.zshrc:

    export PATH="$HOME/.cabin/bin:$PATH"

Then restart your shell."#
        );
    }

    /// Creating `~/.bash_profile` would stop a login bash reading the
    /// `~/.profile` it reads now.
    #[cfg(target_os = "macos")]
    #[test]
    fn bash_on_macos_gets_the_startup_file_it_already_reads() {
        let home = tempfile::tempdir().unwrap();
        let hint = || {
            unix_path_hint(
                &home.path().join("bin"),
                Some(home.path()),
                Some(Shell::Bash),
                None,
            )
        };
        std::fs::write(home.path().join(".profile"), "").unwrap();
        assert!(hint().contains("line to ~/.profile:"), "{}", hint());
        std::fs::write(home.path().join(".bash_profile"), "").unwrap();
        assert!(hint().contains("line to ~/.bash_profile:"), "{}", hint());
    }

    /// `ZDOTDIR` and `XDG_CONFIG_HOME` move the file the shell reads.
    #[test]
    fn a_moved_startup_file_is_named_where_it_is() {
        let bin = Path::new("/home/me/.cabin/bin");
        let home = Some(Path::new("/home/me"));
        for (shell, moved) in [(Shell::Zsh, ".zshrc"), (Shell::Fish, "fish/config.fish")] {
            let config = Path::new("/home/me/dots");
            let hint = unix_path_hint(bin, home, Some(shell), Some(config));
            let file = format!("line to {}:", config.join(moved).display());
            assert!(hint.contains(&file), "{hint}");
        }
        let bash = unix_path_hint(bin, home, Some(Shell::Bash), Some(Path::new("/dots")));
        assert!(!bash.contains("/dots"), "{bash}");
    }

    #[test]
    fn each_shell_gets_its_own_file_and_line() {
        let bash = unix("/home/me/.cabin/bin", Some(Shell::Bash));
        let file = if cfg!(target_os = "macos") {
            "line to ~/.bash_profile:"
        } else {
            "line to ~/.bashrc:"
        };
        assert!(bash.contains(file), "{bash}");
        assert!(
            bash.contains(r#"    export PATH="$HOME/.cabin/bin:$PATH""#),
            "{bash}"
        );

        let fish = unix("/home/me/.cabin/bin", Some(Shell::Fish));
        assert!(
            fish.contains("line to ~/.config/fish/config.fish:"),
            "{fish}"
        );
        assert!(
            fish.contains(r#"    fish_add_path "$HOME/.cabin/bin""#),
            "{fish}"
        );
    }

    /// A `--root` outside the home directory is named in full, with
    /// what the shell would read inside the quotes escaped: a backtick
    /// is not special to fish.
    #[test]
    fn a_custom_root_is_quoted_for_the_shell() {
        let bin = r#"/opt/my $tools "a`b\c/bin"#;
        let zsh = unix(bin, Some(Shell::Zsh));
        assert!(
            zsh.starts_with(&format!("{bin} is not in your PATH.")),
            "{zsh}"
        );
        assert!(
            zsh.contains(r#"    export PATH="/opt/my \$tools \"a\`b\\c/bin:$PATH""#),
            "{zsh}"
        );
        let fish = unix(bin, Some(Shell::Fish));
        assert!(
            fish.contains(r#"    fish_add_path "/opt/my \$tools \"a`b\\c/bin""#),
            "{fish}"
        );
    }

    #[test]
    fn an_unknown_shell_or_directory_gets_no_line() {
        let generic = r"/opt/tools/bin is not in your PATH.

To run installed programs from anywhere, add that directory to
PATH in your shell's startup file.";
        assert_eq!(unix("/opt/tools/bin", None), generic);
        let rootless = unix_path_hint(
            Path::new("/opt/tools/bin"),
            Some(Path::new("/")),
            None,
            None,
        );
        assert_eq!(rootless, generic);
        assert_eq!(unix("/opt/tools/bin", Some(Shell::Elvish)), generic);
        for bin in ["/opt/a:b/bin", "/opt/a\nb/bin", "/opt/a\u{202e}b/bin"] {
            let hint = unix(bin, Some(Shell::Zsh));
            assert!(!hint.contains("export"), "{hint}");
        }
        // `$HOME` must not hide what the line cannot hold.
        let hint = unix_path_hint(
            Path::new("/home/a:b/.cabin/bin"),
            Some(Path::new("/home/a:b")),
            Some(Shell::Zsh),
            None,
        );
        assert!(!hint.contains("export"), "{hint}");
    }

    #[test]
    fn windows_is_told_about_the_user_path_variable() {
        let hint = windows_path_hint(Path::new(r"C:\Users\me\.cabin\bin"));
        assert!(
            hint.starts_with(r"C:\Users\me\.cabin\bin is not in your PATH."),
            "{hint}"
        );
        assert!(hint.contains("your user Path\nvariable"), "{hint}");
        assert!(
            hint.contains("\n    C:\\Users\\me\\.cabin\\bin\n"),
            "{hint}"
        );
        assert!(!hint.contains("export"), "{hint}");
    }
}
