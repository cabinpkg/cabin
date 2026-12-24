//! `cabin add` - add a dependency to a `cabin.toml` manifest.
//!
//! Supports two dependency kinds: registry dependencies
//! (`<scope>/<name>@<REQ>`) and local path dependencies
//! (`--path <dir>`).
//! The manifest is edited format-preservingly via
//! [`cabin_manifest::edit`].

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;
use semver::VersionReq;

use cabin_manifest::edit::{self, DepTable, NewDependency};

use crate::cli::term_verbosity::Reporter;

#[derive(Debug, Args)]
pub(crate) struct AddArgs {
    /// Dependency to add.  A registry dependency is
    /// `<scope>/<name>@<REQ>` (both parts required).  With `--path`,
    /// the name is omitted and taken from the depended-on package.
    #[arg(value_name = "DEP")]
    pub dep: Option<String>,

    /// Add a local path dependency rooted at <PATH>.  The entry names
    /// the directory relative to the manifest being edited.
    #[arg(long, value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// Add the entry to `[dev-dependencies]` instead of
    /// `[dependencies]`.
    #[arg(long, conflicts_with = "build")]
    pub dev: bool,

    /// Add the entry to `[build-dependencies]` instead of
    /// `[dependencies]`.
    #[arg(long)]
    pub build: bool,

    /// Features to enable on the dependency.  Repeatable and/or
    /// comma-separated (`--features a,b`).  An entry that stays a
    /// registry or a path dependency keeps the features it lists.
    #[arg(short = 'F', long, value_name = "FEATURES")]
    pub features: Vec<String>,

    /// Disable the dependency's default features
    /// (`default-features = false`).
    #[arg(long)]
    pub no_default_features: bool,

    /// Enable the dependency's default features again by removing an
    /// existing `default-features = false`.
    #[arg(long, conflicts_with = "no_default_features")]
    pub default_features: bool,

    /// Path to the cabin.toml manifest.  Defaults to the current
    /// package's manifest.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Workspace package-selection flags.  Inside a workspace, a single
    /// `--package <name>` chooses which member's manifest to edit; the
    /// default is the package of the current directory.
    #[command(flatten)]
    pub workspace_selection: super::WorkspaceSelectionArgs,
}

/// The version detail rendered in the `Adding …` status line.
enum AddStatus {
    /// A registry dependency's declared requirement:
    /// `Adding fmtlib/fmt@^10 …`.  No registry is queried, so there
    /// is no concrete version to report.
    Requirement(String),
    /// A local path dependency: `Adding mylib (local) …`.
    Local,
}

pub(crate) fn add(args: &AddArgs, reporter: Reporter) -> Result<()> {
    let manifest_path = super::manifest_edit::selected_manifest(
        args.manifest_path.as_deref(),
        &args.workspace_selection,
        "add",
    )?;
    let mut doc = super::manifest_edit::read_document(&manifest_path)?;
    if doc.get("package").is_none() {
        bail!(
            "{} is not a package manifest; `cabin add` needs a manifest with a [package] table",
            manifest_path.display()
        );
    }

    let table = DepTable::from_flags(args.dev, args.build);
    let features = split_features(&args.features);

    let (dep, status) = if let Some(path) = &args.path {
        if args.dep.is_some() {
            bail!(
                "do not pass a dependency name with `--path`; the name is taken from the package \
                 at that path (Cabin does not support renamed dependencies)"
            );
        }
        build_path_dependency(path, &manifest_path, features, args)?
    } else {
        build_registry_dependency(args, features)?
    };

    // No two packages of one graph share a name, so an entry under the
    // package's own name fails once something follows it, whatever source
    // it gives.  The name is `toml_edit` text, which Verus has no model
    // of; `add_refuses_the_package_itself` covers the comparison.
    let package = doc.get("package").and_then(|package| package.get("name"));
    if package.and_then(|name| name.as_str()) == Some(&dep.name) {
        bail!("cannot add `{}` as a dependency to itself", dep.name);
    }

    edit::upsert_dependency(&mut doc, table, &dep)?;
    super::manifest_edit::write_document(&manifest_path, &doc)?;

    let table_label = table.header();
    let name = &dep.name;
    match status {
        AddStatus::Requirement(req) => {
            reporter.status("Adding", format_args!("{name}@{req} to {table_label}"));
        }
        AddStatus::Local => {
            reporter.status("Adding", format_args!("{name} (local) to {table_label}"));
        }
    }
    // Declaring the dependency does not link it: in Cabin each target's
    // `deps` list is what pulls a dependency in.  Remind the
    // user of that follow-up step (mirrors the linker-error diagnostic
    // in `cabin-build`).  No target can link a build dependency.
    if table.links_to_targets() {
        reporter.note(format_args!(
            "`[{table_label}]` makes `{name}` available; add `{name}` to a target's `deps` to \
             link it, e.g. `deps = [\"{name}\"]`"
        ));
    }
    Ok(())
}

/// Resolve a registry dependency (`<scope>/<name>@<REQ>`).  Registry
/// packages are always scoped, so a bare name fails with that
/// explanation instead of a lookup: `cabin add` never queries a
/// registry, which is also why the requirement must be explicit -
/// there is no "latest version" to default to (use `@*` for a
/// deliberately unconstrained requirement).
fn build_registry_dependency(
    args: &AddArgs,
    features: Vec<String>,
) -> Result<(NewDependency, AddStatus)> {
    let spec = args
        .dep
        .as_deref()
        .context("`cabin add` requires a dependency, e.g. `cabin add fmtlib/fmt@^10`")?;
    let (name, req) = split_dep_spec(spec);
    let name = cabin_core::PackageName::new(name)
        .map_err(|err| anyhow::anyhow!("invalid package name `{name}`: {err}"))?;
    if !name.is_scoped() {
        bail!(
            "registry packages are named `<scope>/<name>` (e.g. `fmtlib/fmt`), but `{name}` is a \
             bare name; pass the package's full scoped name, or use \
             `cabin add --path <dir>` for a local package",
            name = name.as_str()
        );
    }
    let Some(req_str) = req else {
        bail!(
            "specify a version requirement for the registry dependency, e.g. `cabin add {name}@^1` \
             (`cabin add` does not query the registry for the newest version)",
            name = name.as_str()
        );
    };
    parse_req(name.as_str(), req_str)?;

    let dep = NewDependency {
        name: name.as_str().to_owned(),
        version: Some(req_str.to_owned()),
        path: None,
        features,
        default_features: default_features(args),
    };
    Ok((dep, AddStatus::Requirement(req_str.to_owned())))
}

/// Resolve a `--path` dependency.  The dependency key is always the
/// depended-on package's own name (Cabin requires the manifest key to
/// match the package name - there are no renamed/aliased deps), so the
/// target manifest is read to derive it, which also validates that the
/// path points at a real package.
fn build_path_dependency(
    path: &Path,
    manifest_path: &Path,
    features: Vec<String>,
    args: &AddArgs,
) -> Result<(NewDependency, AddStatus)> {
    let dep_manifest = path.join(super::MANIFEST_FILENAME);
    let parsed = cabin_manifest::load_manifest(&dep_manifest)
        .with_context(|| format!("failed to read the package at {}", dep_manifest.display()))?;
    let package = parsed.package.with_context(|| {
        format!(
            "{} has no [package] table; `--path` must point at a package",
            dep_manifest.display()
        )
    })?;

    let path = relative_to_manifest(path, manifest_path)
        .with_context(|| format!("failed to resolve --path `{}`", path.display()))?;
    let path = path
        .to_str()
        .with_context(|| format!("--path `{}` must be valid UTF-8", path.display()))?
        .replace(MAIN_SEPARATOR, "/");
    let dep = NewDependency {
        name: package.name.as_str().to_owned(),
        version: None,
        path: Some(path),
        features,
        default_features: default_features(args),
    };
    Ok((dep, AddStatus::Local))
}

/// The directory `path` names from the current directory, as the
/// manifest reaches it: up to the nearest directory that holds both, and
/// down the way `path` spells it, so a link below that directory keeps
/// its name.  Above it, two spellings are one directory, which only the
/// file system can tell.
///
/// So the result rests on `canonicalize` and `Path`, which Verus has no
/// model of, and assumes no link changes meanwhile;
/// `add_path_is_relative_to_the_current_directory` covers it.
fn relative_to_manifest(path: &Path, manifest_path: &Path) -> std::io::Result<PathBuf> {
    let manifest_dir = cabin_fs::canonicalize(manifest_path.with_file_name("."))?;
    let path = cabin_fs::canonicalize(".")?.join(path);
    // `absolute` drops each `..` on Windows, `resolve_dot_dots` on Unix.
    let path = cabin_fs::resolve_dot_dots(&std::path::absolute(path)?)?;
    for shared in path.ancestors() {
        if let Ok(apart) = manifest_dir.strip_prefix(cabin_fs::canonicalize(shared)?) {
            let mut relative: PathBuf = apart.iter().map(|_| "..").collect();
            relative.extend(path.strip_prefix(shared).into_iter().flatten());
            return Ok(relative);
        }
    }
    // Another Windows drive.
    Ok(path)
}

/// Split a `<name>@<req>` dependency spec; `<name>` alone yields no
/// requirement.
pub(super) fn split_dep_spec(spec: &str) -> (&str, Option<&str>) {
    match spec.split_once('@') {
        Some((name, req)) => (name, Some(req)),
        None => (spec, None),
    }
}

/// Parse a version requirement the same lenient way the manifest parser
/// does, so `cabin add foo@1.2` and a hand-written `foo = "1.2"` agree.
pub(super) fn parse_req(name: &str, raw: &str) -> Result<VersionReq> {
    cabin_core::version_req::parse_lenient(raw)
        .map_err(|err| anyhow::anyhow!("invalid version requirement `{raw}` for `{name}`: {err}"))
}

/// What `--no-default-features` / `--default-features` ask of the
/// entry's `default-features` key; `None` leaves it alone.
fn default_features(args: &AddArgs) -> Option<bool> {
    if args.no_default_features {
        Some(false)
    } else {
        args.default_features.then_some(true)
    }
}

/// Flatten repeated and comma/space-separated `--features` values into a
/// single list, dropping empty entries.
pub(super) fn split_features(raw: &[String]) -> Vec<String> {
    raw.iter()
        .flat_map(|value| value.split([',', ' ']))
        .filter(|feature| !feature.is_empty())
        .map(str::to_owned)
        .collect()
}
