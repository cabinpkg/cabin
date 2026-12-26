//! `cabin add` - add dependencies to a `cabin.toml` manifest.
//!
//! Writes registry dependencies (`<scope>/<name>@<REQ>`), local path
//! dependencies (`--path <dir>`), and for a name alone the source found
//! for it.  Only such a name that nothing local has is looked up in the
//! index.
//! The manifest is edited format-preservingly via
//! [`cabin_manifest::edit`].

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;
use semver::VersionReq;

use cabin_core::{DEFAULT_FEATURE_KEY, Features, PackageName};
use cabin_manifest::edit::{self, NewDependency};

use crate::cli::term_verbosity::Reporter;

#[derive(Debug, Args)]
pub(crate) struct AddArgs {
    /// Dependencies to add.  A registry dependency is
    /// `<scope>/<name>@<REQ>`.  Without `@<REQ>`, the source is the one
    /// this manifest or its workspace already gives the name, else the
    /// newest release in the index.  With `--path`, the name is omitted
    /// and taken from the depended-on package.
    #[arg(value_name = "DEP")]
    pub deps: Vec<String>,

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

    /// Add the entry only for the platforms that match <CFG>, such as
    /// `cfg(os = "linux")`.
    #[arg(long, value_name = "CFG")]
    pub platform: Option<String>,

    /// Write `optional = true`, so that the dependency is used only
    /// where a feature enables it with `dep:<name>` or
    /// `<name>/<feature>`.
    #[arg(long, conflicts_with_all = ["no_optional", "dev"])]
    pub optional: bool,

    /// Always use the dependency again, by removing an existing
    /// `optional = true` and the `dep:<name>` entries of features that
    /// need it.
    #[arg(long, conflicts_with = "dev")]
    pub no_optional: bool,

    /// Features to enable on the dependency, when only one is added.
    /// Repeatable and/or comma-separated (`--features a,b`).  An entry
    /// that keeps its kind of source (registry, path, workspace) keeps
    /// the features it lists.
    #[arg(short = 'F', long, value_name = "FEATURES")]
    pub features: Vec<String>,

    /// Disable the dependency's default features
    /// (`default-features = false`).
    #[arg(long)]
    pub no_default_features: bool,

    /// Enable the dependency's default features again by removing an
    /// existing `default-features = false`, or by writing `true` where
    /// the entry inherits from the workspace.
    #[arg(long, conflicts_with = "no_default_features")]
    pub default_features: bool,

    /// Path to a directory containing the local JSON package index
    /// to look a release up in.  Overrides the `[registry]` config
    /// setting and the default registry.
    #[arg(long, value_name = "PATH")]
    pub index_path: Option<PathBuf>,

    /// Sparse HTTP index URL to look a release up in.  Mutually
    /// exclusive with `--index-path`.
    #[arg(long, value_name = "URL")]
    pub index_url: Option<String>,

    /// Forbid network access: a release can be looked up only in a
    /// local index, or in the copy of a URL index that earlier runs
    /// saved in the cache.
    #[arg(long)]
    pub offline: bool,

    /// Report the change without writing the manifest.
    #[arg(short = 'n', long)]
    pub dry_run: bool,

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

    let place = super::manifest_edit::place(&doc, args.dev, args.build, args.platform.as_deref())?;
    let features = split_features(&args.features);

    if args.deps.len() > 1 && !features.is_empty() {
        bail!(
            "`--features` takes one dependency at a time, because a feature belongs to one \
             package; run `cabin add` again for the others"
        );
    }

    let mut deps = Vec::new();
    if let Some(path) = &args.path {
        if !args.deps.is_empty() {
            bail!(
                "do not pass a dependency name with `--path`; the name is taken from the package \
                 at that path (Cabin does not support renamed dependencies)"
            );
        }
        deps.push(build_path_dependency(path, &manifest_path, &features)?);
    } else if args.deps.is_empty() {
        bail!("`cabin add` requires a dependency, e.g. `cabin add fmtlib/fmt@^10`");
    }
    for spec in &args.deps {
        let (name, req) = split_dep_spec(spec);
        let name = parse_name(name)?;
        // The last of the two would win, whatever is reported for the first.
        // Verus has no model of the name's type;
        // `add_takes_several_dependencies_or_adds_none` covers it.
        if deps
            .iter()
            .any(|dep: &NewDependency| dep.name == name.as_str())
        {
            bail!("`{}` is named more than once", name.as_str());
        }
        deps.push(if let Some(req) = req {
            require_scope(&name)?;
            parse_req(name.as_str(), req)?;
            NewDependency {
                name: name.as_str().to_owned(),
                version: Some(req.to_owned()),
                ..NewDependency::default()
            }
        } else if let Some(source) = edit::declared_source(&doc, &place, name.as_str()) {
            source
        } else {
            find_source(&name, &manifest_path, &features, args, reporter)?
        });
    }

    let mut removed = Vec::new();
    for dep in &mut deps {
        dep.features.clone_from(&features);
        dep.default_features = edit::switched(args.default_features, args.no_default_features);
        dep.optional = edit::switched(args.optional, args.no_optional);

        // No two packages of one graph share a name, so an entry under the
        // package's own name fails once something follows it, whatever source
        // it gives.  The name is `toml_edit` text, which Verus has no model
        // of; `add_refuses_the_package_itself` covers the comparison.
        let package = doc.get("package").and_then(|package| package.get("name"));
        if package.and_then(|name| name.as_str()) == Some(&dep.name) {
            bail!("cannot add `{}` as a dependency to itself", dep.name);
        }
        edit::upsert_dependency(&mut doc, place.clone(), dep)?;
        // All the flag decides here is whether the document is cleaned up,
        // an edit of `toml_edit`'s tree, which Verus has no model of.  That
        // the call above has removed the key by now is assumed;
        // `add_sets_and_clears_optional` covers both.
        if args.no_optional {
            let places = edit::remove_feature_uses(&mut doc, &dep.name);
            removed.extend(places.into_iter().map(|place| (dep.name.clone(), place)));
        }
    }
    edit::check_condition_order(&doc)?;
    // All the flag decides here is whether the file is written, an effect
    // Verus has no model of.  That nothing else writes the manifest is
    // assumed; `a_dry_run_of_add_or_remove_leaves_the_manifest_alone`
    // covers both.
    if !args.dry_run {
        super::manifest_edit::write_document(&manifest_path, &doc)?;
    }

    for dep in &deps {
        let name = &dep.name;
        let source = match &dep.version {
            Some(req) => format!("@{req}"),
            None if dep.workspace => " (workspace)".to_owned(),
            None => " (local)".to_owned(),
        };
        reporter.status("Adding", format_args!("{name}{source} to {place}"));
    }
    for (name, place) in removed {
        reporter.status("Removing", format_args!("dep:{name} from {place}"));
    }
    // Declaring a dependency does not link it: in Cabin each target's
    // `deps` list is what pulls a dependency in.  Remind the
    // user of that follow-up step (mirrors the linker-error diagnostic
    // in `cabin-build`).  No target can link a build dependency.
    if place.table.links_to_targets() {
        let list = |quote: char| {
            let names: Vec<String> = deps
                .iter()
                .map(|dep| format!("{quote}{}{quote}", dep.name))
                .collect();
            names.join(", ")
        };
        let names = list('`');
        reporter.note(format_args!(
            "`[{place}]` makes {names} available; add {names} to a target's `deps` to \
             link {}, e.g. `deps = [{}]`{}",
            if deps.len() == 1 { "it" } else { "them" },
            list('"'),
            if place.condition.is_some() {
                "; that target then builds only for platforms with such an entry"
            } else {
                ""
            },
        ));
    }
    if args.optional {
        let entries: Vec<String> = deps
            .iter()
            .map(|dep| format!("\"dep:{}\"", dep.name))
            .collect();
        reporter.note(format_args!(
            "an optional dependency is used only where a feature enables it, e.g. `extra = [{}]` \
             in `[features]`",
            entries.join(", ")
        ));
    }
    if args.dry_run {
        reporter.warning(format_args!("aborting add due to dry run"));
    }
    Ok(())
}

/// The source of a dependency that is named alone and that the edited
/// manifest does not declare: the workspace's shared one, the local
/// package of that name, else the newest release in the index.
///
/// The order rests on what the manifests, the workspace and the index
/// hold, which Verus has no model of;
/// `add_reuses_the_source_the_workspace_gives_a_name` covers it, and
/// `add_writes_the_newest_release_of_the_index` that a patched name is
/// still looked up.
fn find_source(
    name: &PackageName,
    manifest_path: &Path,
    features: &[String],
    args: &AddArgs,
    reporter: Reporter,
) -> Result<NewDependency> {
    let root_manifest = super::resolve_invocation_manifest(args.manifest_path.as_deref())?;
    let root = super::manifest_edit::read_document(&root_manifest)?;
    let shared = root.get("workspace").and_then(|w| w.get("dependencies"));
    if shared.is_some_and(|shared| shared.get(name.as_str()).is_some()) {
        return Ok(NewDependency {
            name: name.as_str().to_owned(),
            workspace: true,
            ..NewDependency::default()
        });
    }

    let mut workspace = super::workspace_prep::load_workspace_and_patches(&root_manifest, false)?;
    if workspace.graph.index_of(name.as_str()).is_none() {
        // An index may have another package under the name of a local one.
        workspace.load_dev_paths(&root_manifest).map_err(|err| {
            anyhow::anyhow!(
                "failed to tell whether `{0}` is a local package: {err:#}; `cabin add {0}@<REQ>` \
                 needs no lookup",
                name.as_str()
            )
        })?;
    }
    // Only `[patch]` puts a package here that stands in for a release.
    let local = workspace.graph.index_of(name.as_str());
    if let Some(local) = local.filter(|_| workspace.active_patches.get(name).is_none()) {
        let local = &workspace.graph.packages[local];
        check_features(name, features, &local.package.features)?;
        return path_dependency(name, &local.manifest_dir, manifest_path);
    }

    require_scope(name)?;
    let (index, entry) = super::resolve::read_index_entry(
        name,
        args.index_path.as_deref(),
        args.index_url.as_deref(),
        crate::cli::config::effective_offline(args.offline)?,
        &workspace.effective_config,
        Some(&workspace.graph.root_dir),
        reporter,
    )
    .with_context(|| {
        format!(
            "failed to look up a version of `{0}`; `cabin add {0}@<REQ>` needs no lookup",
            name.as_str()
        )
    })?;
    let name = name.as_str();
    let entry = entry.with_context(|| format!("`{name}` is not in {index}"))?;
    let (version, meta) = entry
        .latest()
        .with_context(|| format!("{index} has no version of `{name}` that is not yanked"))?;
    check_features(&entry.name, features, &meta.features)?;
    Ok(NewDependency {
        name: name.to_owned(),
        version: Some(version.to_string()),
        ..NewDependency::default()
    })
}

/// Registry packages are always scoped, so a bare name fails with that
/// explanation instead of a lookup.
fn require_scope(name: &PackageName) -> Result<()> {
    if !name.is_scoped() {
        bail!(
            "registry packages are named `<scope>/<name>` (e.g. `fmtlib/fmt`), but `{}` is a \
             bare name; pass the package's full scoped name, or use \
             `cabin add --path <dir>` for a local package",
            name.as_str()
        );
    }
    Ok(())
}

/// Refuse a feature the package at hand does not declare; `default`
/// always exists.  The names are map keys, on which Verus cannot run
/// this search; `add_writes_the_newest_release_of_the_index` and
/// `add_reuses_the_source_the_workspace_gives_a_name` cover it.
fn check_features(name: &PackageName, wanted: &[String], declared: &Features) -> Result<()> {
    let quoted = |names: Vec<&String>| {
        let names: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
        names.join(", ")
    };
    let declared = &declared.features;
    let unknown: Vec<&String> = wanted
        .iter()
        .filter(|name| *name != DEFAULT_FEATURE_KEY && !declared.contains_key(*name))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let has = if declared.is_empty() {
        "no features".to_owned()
    } else {
        quoted(declared.keys().collect())
    };
    bail!(
        "`{}` has no feature {}; it has {has}",
        name.as_str(),
        quoted(unknown)
    );
}

/// Resolve a `--path` dependency.  The dependency key is always the
/// depended-on package's own name (Cabin requires the manifest key to
/// match the package name - there are no renamed/aliased deps), so the
/// target manifest is read to derive it, which also validates that the
/// path points at a real package.
fn build_path_dependency(
    path: &Path,
    manifest_path: &Path,
    features: &[String],
) -> Result<NewDependency> {
    let dep_manifest = path.join(super::MANIFEST_FILENAME);
    let parsed = cabin_manifest::load_manifest(&dep_manifest)
        .with_context(|| format!("failed to read the package at {}", dep_manifest.display()))?;
    let package = parsed.package.with_context(|| {
        format!(
            "{} has no [package] table; `--path` must point at a package",
            dep_manifest.display()
        )
    })?;

    check_features(&package.name, features, &package.features)?;
    path_dependency(&package.name, path, manifest_path)
}

/// The entry for the package `name` in the directory `path`.
fn path_dependency(name: &PackageName, path: &Path, manifest_path: &Path) -> Result<NewDependency> {
    let path = relative_to_manifest(path, manifest_path)
        .with_context(|| format!("failed to resolve `{}`", path.display()))?;
    let path = path
        .to_str()
        .with_context(|| format!("the path `{}` must be valid UTF-8", path.display()))?
        .replace(MAIN_SEPARATOR, "/");
    if cabin_fs::path::refused_project_path(&path) {
        return Err(cabin_manifest::ManifestError::NetworkPath(path).into());
    }
    Ok(NewDependency {
        name: name.as_str().to_owned(),
        path: Some(path),
        ..NewDependency::default()
    })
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

/// Split `<name>@<version>` at its `@`.
///
/// Not a URL with a password, given by mistake: errors can only hide that while
/// the URL is whole.  No name has a colon (`PackageName::new`).
///
/// Outside Verus: `str::split_once` and `str::contains` have no specification.
/// `a_mistake_on_the_command_line_is_shown_without_credentials` covers them.
pub(super) fn split_spec(spec: &str) -> Option<(&str, &str)> {
    spec.split_once('@')
        .filter(|(name, _)| !(name.contains(":/") && cabin_core::url_contains_credentials(spec)))
}

/// The package that `name` names.  The error hides the password of a URL given
/// by mistake.
pub(super) fn parse_name(name: &str) -> Result<PackageName> {
    PackageName::new(name).map_err(|err| {
        let [name, err] = [name, &err.to_string()].map(cabin_core::hide_credentials);
        anyhow::anyhow!("invalid package name `{name}`: {err}")
    })
}

/// Split a `<name>@<req>` dependency spec; `<name>` alone yields no
/// requirement.
pub(super) fn split_dep_spec(spec: &str) -> (&str, Option<&str>) {
    match split_spec(spec) {
        Some((name, req)) => (name.trim(), Some(req.trim())),
        None => (spec, None),
    }
}

/// Parse a version requirement the same lenient way the manifest parser
/// does, so `cabin add foo@1.2` and a hand-written `foo = "1.2"` agree.
pub(super) fn parse_req(name: &str, raw: &str) -> Result<VersionReq> {
    cabin_core::version_req::parse_lenient(raw)
        .map_err(|err| anyhow::anyhow!("invalid version requirement `{raw}` for `{name}`: {err}"))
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
