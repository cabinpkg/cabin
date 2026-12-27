use crate::discovery::root_trusted;
use crate::error::{NoWorkspace, WorkspaceError};
use cabin_core::{
    DependencySource, WorkspaceDependencies, WorkspacePackage, WorkspaceStandardDefaults,
};
use cabin_manifest::WorkspaceTable;
use camino::Utf8Path;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use vstd::prelude::*;

use super::{canonicalize, expand_pattern, parse_manifest};

/// What a workspace root shares with the packages that ask for it.
pub(super) struct SharedTables {
    /// The root's manifest.
    pub(super) manifest_path: PathBuf,
    /// `[workspace.dependencies]`, with absolute paths.
    pub(super) dependencies: WorkspaceDependencies,
    pub(super) standards: WorkspaceStandardDefaults,
    pub(super) package: WorkspacePackage,
}

impl SharedTables {
    pub(super) fn new(
        manifest_path: &Path,
        workspace: &WorkspaceTable,
    ) -> Result<Self, WorkspaceError> {
        let root_dir = manifest_path.parent().unwrap_or(manifest_path);
        let mut dependencies = workspace.dependencies.clone();
        for dep in dependencies.values_mut() {
            // An absolute path replaces the base it is joined to, so
            // the directory of the package that uses it, which
            // `resolve_dep_manifest_path` joins, does not apply.
            if let DependencySource::Path(path) = &mut dep.source {
                let root = Utf8Path::from_path(root_dir).ok_or_else(|| WorkspaceError::Io {
                    path: root_dir.to_path_buf(),
                    source: std::io::Error::other("workspace root path is not valid UTF-8"),
                })?;
                *path = root.join(&*path);
            }
        }
        Ok(Self {
            manifest_path: manifest_path.to_path_buf(),
            dependencies,
            standards: workspace.standards,
            package: workspace.package.clone(),
        })
    }
}

/// A workspace root, and which directories it keeps out.
struct Root {
    shared: SharedTables,
    /// The directories that `exclude` names.
    excluded: BTreeSet<PathBuf>,
    /// The manifests that `members` names outside of those directories,
    /// collected only when there are any.
    listed: BTreeSet<PathBuf>,
}

impl Root {
    fn new(manifest_path: &Path, workspace: &WorkspaceTable) -> Result<Self, WorkspaceError> {
        let shared = SharedTables::new(manifest_path, workspace)?;
        let root_dir = manifest_path.parent().unwrap_or(manifest_path);
        // What the other members of this workspace look like does not
        // matter here, so a pattern that matches none is no error.
        let directories = |patterns: &[String], field| {
            let mut directories = Vec::new();
            for pattern in patterns {
                directories.extend(expand_pattern(root_dir, pattern, field)?);
            }
            Ok::<_, WorkspaceError>(directories)
        };
        let excluded: BTreeSet<PathBuf> = directories(&workspace.exclude, "workspace.exclude")?
            .iter()
            .filter_map(|dir| canonicalize(dir).ok())
            .collect();
        let listed = if excluded.is_empty() {
            BTreeSet::new()
        } else {
            directories(&workspace.members, "workspace.members")?
                .iter()
                .filter(|dir| canonicalize(dir).is_ok_and(|dir| !excluded.contains(&dir)))
                .filter_map(|dir| canonicalize(&dir.join("cabin.toml")).ok())
                .collect()
        };
        Ok(Self {
            shared,
            excluded,
            listed,
        })
    }

    /// Whether this workspace keeps the package at `manifest_path` out.
    ///
    /// Verus has no model of the directories that a pattern matches;
    /// `an_excluded_package_does_not_inherit` covers them, and
    /// `a_member_behind_a_linked_manifest_is_not_excluded` the manifests.
    fn excludes(&self, manifest_path: &Path) -> bool {
        let named: Vec<bool> = manifest_path
            .ancestors()
            .skip(1)
            .map(|dir| self.excluded.contains(dir))
            .collect();
        is_excluded(&named, self.listed.contains(manifest_path))
    }
}

/// The workspaces that the packages of one graph belong to.
pub(super) struct Workspaces<'a> {
    /// The manifest that the command loads, if it has a `[workspace]`.
    loaded: Option<(&'a Path, &'a WorkspaceTable)>,
    /// What each manifest declares, read once however many packages are
    /// below it.  Being in here says nothing about trust.
    read: HashMap<PathBuf, Option<Root>>,
}

impl<'a> Workspaces<'a> {
    pub(super) fn new(manifest_path: &'a Path, workspace: Option<&'a WorkspaceTable>) -> Self {
        Self {
            loaded: workspace.map(|workspace| (manifest_path, workspace)),
            read: HashMap::new(),
        }
    }

    /// What the loaded workspace shares with `package`, one of its members
    /// or the package that the command loads alone.
    ///
    /// # Errors
    /// [`WorkspaceError::NoWorkspaceToInheritFrom`] for a package that is
    /// loaded alone, and the errors of [`Root::new`].
    pub(super) fn loaded(
        &mut self,
        package: &cabin_core::Package,
        manifest_path: &Path,
    ) -> Result<&SharedTables, WorkspaceError> {
        match self.loaded {
            Some((root, workspace)) => Ok(&self.root(root, workspace)?.shared),
            None => Err(refusal(package, manifest_path, NoWorkspace::LoadedAlone)),
        }
    }

    /// What its own workspace shares with `package`, which is not a member
    /// of the loaded one: that of its own manifest, whose table is
    /// `workspace`, or else the nearest above, whether it lists the package
    /// or not.
    ///
    /// Verus has no model of the parsed tables and paths that decide
    /// whether to look above, and from where on:
    /// `each_package_of_a_chain_inherits_from_its_own_workspace` covers the
    /// first, `a_manifest_beside_the_loaded_one_speaks_for_itself` the
    /// second.
    ///
    /// # Errors
    /// [`WorkspaceError::NoWorkspaceToInheritFrom`] when there is none, and
    /// the errors of reading a manifest on the way.
    pub(super) fn nearest(
        &mut self,
        package: &cabin_core::Package,
        manifest_path: &Path,
        workspace: Option<&WorkspaceTable>,
    ) -> Result<&SharedTables, WorkspaceError> {
        if let Some(workspace) = workspace {
            return Ok(&self.root(manifest_path, workspace)?.shared);
        }
        let mut above = Vec::new();
        let mut found = Vec::new();
        for dir in manifest_path.ancestors().skip(2) {
            let root = self.manifest_of(dir);
            let candidate = self.candidate(&root, manifest_path)?;
            above.push(root);
            found.push(candidate);
            if matches!(candidate, Candidate::Root) {
                break;
            }
        }
        let reason = match nearest_root(&found) {
            Ok(at) => {
                let root = self.read[&above[at]].as_ref();
                return Ok(&root.expect("the candidate declares a workspace").shared);
            }
            Err(None) => NoWorkspace::Absent,
            Err(Some(at)) => match found[at] {
                Candidate::Excluded => NoWorkspace::Excluded(above.swap_remove(at)),
                _ => NoWorkspace::Untrusted(above.swap_remove(at)),
            },
        };
        Err(refusal(package, manifest_path, reason))
    }

    /// The manifest that can make `dir` a workspace: the loaded one in its
    /// directory, whatever its file is called, and `cabin.toml` elsewhere.
    ///
    /// Verus has no model of paths;
    /// `a_manifest_beside_the_loaded_one_speaks_for_itself` covers both.
    fn manifest_of(&self, dir: &Path) -> PathBuf {
        match self.loaded {
            Some((root, _)) if root.parent() == Some(dir) => root.to_path_buf(),
            _ => dir.join("cabin.toml"),
        }
    }

    /// What the manifest `root` is to the package at `manifest_path`
    /// below it.
    ///
    /// Which files exist, who owns them and what the TOML parser reads
    /// have no Verus model; the `a_root_*` tests cover the trust check,
    /// which the loaded manifest does not need, because the user chose it.
    fn candidate(
        &mut self,
        root: &Path,
        manifest_path: &Path,
    ) -> Result<Candidate, WorkspaceError> {
        if let Some((loaded, workspace)) = self.loaded
            && loaded == root
        {
            self.root(root, workspace)?;
        } else if !root.is_file() {
            return Ok(Candidate::NoWorkspace);
        } else if !root_trusted(root, manifest_path) {
            // As in `discover_manifest`, only what could be a root is
            // worth naming in the error.
            return Ok(match parse_manifest(root) {
                Ok(parsed) if parsed.workspace.is_none() => Candidate::NoWorkspace,
                _ => Candidate::Untrusted,
            });
        } else if !self.read.contains_key(root) {
            let workspace = parse_manifest(root)?.workspace;
            let read = workspace
                .map(|workspace| Root::new(root, &workspace))
                .transpose()?;
            self.read.insert(root.to_path_buf(), read);
        }
        Ok(match &self.read[root] {
            None => Candidate::NoWorkspace,
            Some(root) if root.excludes(manifest_path) => Candidate::Excluded,
            Some(_) => Candidate::Root,
        })
    }

    /// The workspace that the manifest at `path` declares with `workspace`.
    fn root(&mut self, path: &Path, workspace: &WorkspaceTable) -> Result<&Root, WorkspaceError> {
        let read = self.read.entry(path.to_path_buf()).or_default();
        let root = match read.take() {
            Some(root) => root,
            None => Root::new(path, workspace)?,
        };
        Ok(read.insert(root))
    }
}

fn refusal(
    package: &cabin_core::Package,
    manifest_path: &Path,
    reason: NoWorkspace,
) -> WorkspaceError {
    WorkspaceError::NoWorkspaceToInheritFrom {
        package: package.name.as_str().to_owned(),
        path: manifest_path.to_path_buf(),
        marker: package.workspace_marker().unwrap_or_default(),
        reason,
    }
}

verus! {

/// Only a package outside both the root and the listed members looks
/// for its own workspace. Verus cannot check canonical path comparisons.
/// `expand_workspace_members` sorts the paths searched by `binary_search`;
/// `a_root_package_and_its_members_inherit_from_the_loaded_workspace`
/// covers nested members and an unlisted dependency. The separate root
/// check is covered by `standalone_package_standard_marker_errors`.
pub(super) fn is_primary(root: bool, member: Result<usize, usize>) -> (primary: bool)
    ensures
        !primary <==> !root && member is Err,
{
    root || member.is_ok()
}

/// Whether a workspace keeps a package out.  `named` says of the package's
/// directory and of each one above whether `exclude` names it, and
/// `listed` whether the package is a member.
fn is_excluded(named: &[bool], listed: bool) -> (excluded: bool)
    ensures
        excluded == (!listed && exists|at: int| 0 <= at < named@.len() && #[trigger] named@[at]),
{
    if listed {
        return false;
    }
    for name in iter: named
        invariant
            !listed,
            forall|i: int| 0 <= i < iter.index() ==> !#[trigger] named@[i],
    {
        if *name {
            assert(named@[iter.index() as int]);
            return true;
        }
    }
    false
}

/// What the manifest of a directory above a package is to the package.
#[derive(Clone, Copy)]
enum Candidate {
    /// There is none, or it has no `[workspace]`.
    NoWorkspace,
    Excluded,
    /// Another user could have written it, and it may be a root.
    Untrusted,
    Root,
}

/// Of the manifests above a package, nearest first, the one whose workspace
/// it inherits from.  Without one, the first that was refused, for the error.
fn nearest_root(above: &[Candidate]) -> (nearest: Result<usize, Option<usize>>)
    ensures
        match nearest {
            Ok(at) => at < above@.len() && above@[at as int] is Root && forall|i: int|
                0 <= i < at ==> !(#[trigger] above@[i] is Root),
            Err(refused) => {
                &&& forall|i: int| 0 <= i < above@.len() ==> !(#[trigger] above@[i] is Root)
                &&& match refused {
                    Some(at) => at < above@.len() && !(above@[at as int] is NoWorkspace)
                        && forall|i: int| 0 <= i < at ==> #[trigger] above@[i] is NoWorkspace,
                    None => forall|i: int|
                        0 <= i < above@.len() ==> #[trigger] above@[i] is NoWorkspace,
                }
            },
        },
{
    let mut refused: Option<usize> = None;
    for (at, candidate) in iter: above.iter().enumerate()
        invariant
            forall|i: int| 0 <= i < iter.index() ==> !(#[trigger] above@[i] is Root),
            match refused {
                Some(first) => first < iter.index() && !(above@[first as int] is NoWorkspace)
                    && forall|i: int| 0 <= i < first ==> #[trigger] above@[i] is NoWorkspace,
                None => forall|i: int|
                    0 <= i < iter.index() ==> #[trigger] above@[i] is NoWorkspace,
            },
    {
        match candidate {
            Candidate::Root => return Ok(at),
            Candidate::NoWorkspace => {}
            Candidate::Excluded | Candidate::Untrusted => {
                if refused.is_none() {
                    refused = Some(at);
                }
            }
        }
    }
    Err(refused)
}

} // verus!

#[cfg(test)]
mod tests {
    use super::super::{
        PatchedPackageSource, RegistryPolicy, WorkspaceLoadOptions, load_workspace,
        load_workspace_with_options,
    };
    use super::*;
    use crate::graph::{PackageGraph, WorkspacePackage as Loaded};
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use cabin_core::{CStandard, CxxStandard, StandardDeclaration};
    use std::assert_matches;

    fn write(dir: &TempDir, files: &[(&str, &str)]) {
        for (directory, manifest) in files {
            dir.child(directory)
                .child("cabin.toml")
                .write_str(manifest)
                .unwrap();
        }
    }

    /// The manifest of a package that inherits its C and C++ standard and
    /// depends on `dependencies`, given as name and path.
    fn package(name: &str, dependencies: &[(&str, &str)]) -> String {
        let entry = |(name, path)| format!("{name} = {{ path = \"{path}\" }}\n");
        let dependencies: String = dependencies.iter().copied().map(entry).collect();
        format!(
            r#"[package]
name = "{name}"
version = "0.1.0"
c-standard.workspace = true
cxx-standard.workspace = true

[dependencies]
{dependencies}"#
        )
    }

    fn find<'a>(graph: &'a PackageGraph, name: &str) -> &'a Loaded {
        &graph.packages[graph.index_of(name).unwrap()]
    }

    /// `name` inherits both standards from the workspace in `root`.
    fn assert_inherits(
        graph: &PackageGraph,
        name: &str,
        root: &Path,
        standards: (CStandard, CxxStandard),
    ) {
        assert_inherits_from(graph, name, &root.join("cabin.toml"), standards);
    }

    /// `name` inherits both standards from the manifest `root`.
    fn assert_inherits_from(
        graph: &PackageGraph,
        name: &str,
        root: &Path,
        (c, cxx): (CStandard, CxxStandard),
    ) {
        let loaded = find(graph, name);
        let language = &loaded.package.language;
        assert_eq!(
            (language.c_standard, language.cxx_standard),
            (
                Some(StandardDeclaration::Inherited(c)),
                Some(StandardDeclaration::Inherited(cxx))
            ),
            "{name}"
        );
        assert_eq!(
            loaded.inherits_from,
            Some(canonicalize(root).unwrap()),
            "{name}"
        );
    }

    /// Two workspaces that share something else under every key.
    const APP: &str = r#"[workspace]
members = ["main"]
c-standard = "c23"
cxx-standard = "c++23"
interface-c-standard = "c17"
interface-cxx-standard = "c++20"

[workspace.package]
version = "1.0.0"
license = "MIT"
description = "The application."
repository = "https://example.org/app"
homepage = "https://example.org/app/home"
documentation = "https://example.org/app/docs"
keywords = ["app"]

[workspace.dependencies]
detail = { path = "detail" }
fmt = { version = "^1", features = ["app"], default-features = false }
gen = "^3"
"#;
    // The member that is missing is not the consumer's concern.
    const LIB: &str = r#"[workspace]
members = ["core", "missing"]
c-standard = "c11"
cxx-standard = "c++17"
interface-c-standard = "c99"
interface-cxx-standard = "c++14"

[workspace.package]
version = "2.0.0"
license = "Apache-2.0"
description = "The library."
repository = "https://example.org/lib"
homepage = "https://example.org/lib/home"
documentation = "https://example.org/lib/docs"
keywords = ["lib"]

[workspace.dependencies]
detail = { path = "libs/detail" }
fmt = { version = "^2", features = ["lib"] }
gen = { version = "^4", features = ["shared"], default-features = false }
"#;
    const INHERITS_ALL: &str = r#"[package]
name = "core"
version.workspace = true
license.workspace = true
description.workspace = true
repository.workspace = true
homepage.workspace = true
documentation.workspace = true
keywords.workspace = true
c-standard.workspace = true
cxx-standard.workspace = true
interface-c-standard.workspace = true
interface-cxx-standard.workspace = true

[dependencies]
detail.workspace = true

[dev-dependencies]
fmt.workspace = true

[target.'cfg(os = "linux")'.build-dependencies]
gen = { workspace = true, features = ["own"] }
"#;
    /// The same package, with the values of `LIB` written out.
    const LITERAL: &str = r#"[package]
name = "core"
version = "2.0.0"
license = "Apache-2.0"
description = "The library."
repository = "https://example.org/lib"
homepage = "https://example.org/lib/home"
documentation = "https://example.org/lib/docs"
keywords = ["lib"]
c-standard = "c11"
cxx-standard = "c++17"
interface-c-standard = "c99"
interface-cxx-standard = "c++14"

[dependencies]
detail = { path = "../libs/detail" }

[dev-dependencies]
fmt = { version = "^2", features = ["lib"] }

[target.'cfg(os = "linux")'.build-dependencies]
gen = { version = "^4", features = ["shared", "own"], default-features = false }
"#;

    #[test]
    fn a_path_dependency_takes_every_value_from_its_own_workspace() {
        let detail = "[package]\nname = \"detail\"\nversion = \"0.1.0\"\n";
        let main = r#"[package]
name = "main"
version.workspace = true

[dependencies]
core = { path = "../../lib/core" }
"#;
        let load = |core: &str| {
            let dir = TempDir::new().unwrap();
            write(
                &dir,
                &[
                    ("app", APP),
                    ("app/main", main),
                    ("app/detail", detail),
                    ("lib", LIB),
                    ("lib/core", core),
                    ("lib/libs/detail", detail),
                ],
            );
            let graph = load_workspace(dir.path().join("app/cabin.toml")).unwrap();
            let root = canonicalize(dir.path()).unwrap();
            assert_eq!(find(&graph, "main").package.version.to_string(), "1.0.0");
            assert_eq!(
                find(&graph, "detail").manifest_dir,
                root.join("lib/libs/detail")
            );
            let Loaded {
                mut package,
                inherits_from,
                ..
            } = find(&graph, "core").clone();
            // What is left differs only in saying that it is inherited.
            package
                .dependencies
                .retain(|dep| dep.name.as_str() != "detail");
            package.shared_spelling.clear();
            let package = format!("{package:#?}").replace("Inherited(", "Declared(");
            (
                package,
                inherits_from.map(|from| from == root.join("lib/cabin.toml")),
            )
        };
        let (inherits, from_lib) = load(INHERITS_ALL);
        let (literal, from_nowhere) = load(LITERAL);
        assert_eq!(inherits, literal);
        assert_eq!((from_lib, from_nowhere), (Some(true), None));
    }

    const C11: (CStandard, CxxStandard) = (CStandard::C11, CxxStandard::Cxx11);
    const C17: (CStandard, CxxStandard) = (CStandard::C17, CxxStandard::Cxx17);
    const C23: (CStandard, CxxStandard) = (CStandard::C23, CxxStandard::Cxx23);

    const ROOT_11: &str = r#"[workspace]
c-standard = "c11"
cxx-standard = "c++11"
"#;
    const ROOT_17: &str = r#"[workspace]
c-standard = "c17"
cxx-standard = "c++17"
"#;
    const ROOT_23: &str = r#"[workspace]
members = ["main"]
c-standard = "c23"
cxx-standard = "c++23"
"#;

    #[test]
    fn each_package_of_a_chain_inherits_from_its_own_workspace() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            &[
                ("app", ROOT_23),
                ("app/main", &package("main", &[("core", "../../lib/core")])),
                // `members` names neither package of this workspace.
                ("lib", ROOT_17),
                (
                    "lib/core",
                    &package("core", &[("detail", "../deep/detail")]),
                ),
                (
                    "lib/deep/detail",
                    &package("detail", &[("base", "../../base")]),
                ),
                // A package can be the root of its own workspace.
                ("lib/base", &format!("{}\n{ROOT_11}", package("base", &[]))),
            ],
        );
        let graph = load_workspace(dir.path().join("app/cabin.toml")).unwrap();
        assert_inherits(&graph, "main", &dir.path().join("app"), C23);
        assert_inherits(&graph, "core", &dir.path().join("lib"), C17);
        assert_inherits(&graph, "detail", &dir.path().join("lib"), C17);
        assert_inherits(&graph, "base", &dir.path().join("lib/base"), C11);
    }

    #[test]
    fn a_root_package_and_its_members_inherit_from_the_loaded_workspace() {
        let dir = TempDir::new().unwrap();
        let root = format!(
            r#"{}
[workspace]
members = ["z", "a/core", "a/core/app"]
c-standard = "c23"
cxx-standard = "c++23"
"#,
            package("root", &[])
        );
        write(
            &dir,
            &[
                ("", &root),
                ("a", ROOT_17),
                ("a/core", &package("core", &[("other", "../other")])),
                // Directory order puts core first. Manifest order puts app first.
                ("a/core/app", &package("app", &[])),
                ("a/other", &package("other", &[])),
                ("z", &package("last", &[])),
            ],
        );
        let graph = load_workspace(dir.path().join("cabin.toml")).unwrap();
        for name in ["root", "core", "app", "last"] {
            assert_inherits(&graph, name, dir.path(), C23);
        }
        assert_inherits(&graph, "other", &dir.path().join("a"), C17);
    }

    #[test]
    fn a_package_in_nested_workspaces_inherits_from_the_nearest() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            &[
                ("", ROOT_23),
                ("main", &package("main", &[("inner", "../nested/inner")])),
                (
                    "nested",
                    &ROOT_17.replace("[workspace]", "[workspace]\nmembers = [\"inner\"]"),
                ),
                (
                    "nested/inner",
                    &package("inner", &[("outer", "../../outer")]),
                ),
                ("outer", &package("outer", &[])),
            ],
        );
        for loaded in ["", "nested"] {
            let loaded = dir.path().join(loaded).join("cabin.toml");
            let graph = load_workspace(loaded).unwrap();
            assert_inherits(&graph, "inner", &dir.path().join("nested"), C17);
            assert_inherits(&graph, "outer", dir.path(), C23);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_member_behind_a_link_inherits_from_the_workspace_that_loads_it() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            &[
                ("app", ROOT_23),
                ("lib", ROOT_17),
                ("lib/core", &package("core", &[])),
                (
                    "other",
                    &format!(
                        "{}\n{ROOT_11}",
                        package("other", &[("core", "../app/main")])
                    ),
                ),
            ],
        );
        std::os::unix::fs::symlink("../lib/core", dir.path().join("app/main")).unwrap();
        let graph = load_workspace(dir.path().join("app/cabin.toml")).unwrap();
        assert_inherits(&graph, "core", &dir.path().join("app"), C23);
        // To another workspace it is the package that the link leads to.
        let graph = load_workspace(dir.path().join("other/cabin.toml")).unwrap();
        assert_inherits(&graph, "core", &dir.path().join("lib"), C17);
    }

    #[test]
    fn a_patch_inherits_from_its_own_workspace() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            &[
                ("app", ROOT_23),
                (
                    "app/main",
                    &format!("{}fork = \"^0.1\"\n", package("main", &[])),
                ),
                ("forks", ROOT_17),
                ("forks/fork", &package("fork", &[])),
            ],
        );
        let graph = load_workspace_with_options(
            dir.path().join("app/cabin.toml"),
            &WorkspaceLoadOptions {
                registry: &[],
                patches: &[PatchedPackageSource {
                    name: cabin_core::PackageName::new("fork").unwrap(),
                    version: semver::Version::new(0, 1, 0),
                    manifest_path: dir.path().join("forks/fork/cabin.toml"),
                }],
                registry_policy: RegistryPolicy::Strict,
                include_dev_for: &BTreeSet::new(),
            },
        )
        .unwrap();
        assert_inherits(&graph, "main", &dir.path().join("app"), C23);
        assert_inherits(&graph, "fork", &dir.path().join("forks"), C17);
    }

    /// Load `app/main`, whose one dependency is `name` in `path`.
    fn load_with(dir: &TempDir, name: &str, path: &str) -> Result<PackageGraph, WorkspaceError> {
        write(
            dir,
            &[
                ("app", ROOT_23),
                (
                    "app/main",
                    &package("main", &[(name, &format!("../../{path}"))]),
                ),
                (path, &package(name, &[])),
            ],
        );
        load_workspace(dir.path().join("app/cabin.toml"))
    }

    #[test]
    fn a_package_without_a_workspace_does_not_inherit_from_its_consumer() {
        let dir = TempDir::new().unwrap();
        // A manifest without `[workspace]` is not a root.
        write(&dir, &[("lib", &package("lib", &[]))]);
        let error = load_with(&dir, "core", "lib/core").unwrap_err();
        let manifest = canonicalize(&dir.path().join("lib/core/cabin.toml")).unwrap();
        assert_eq!(
            error.to_string(),
            format!(
                "package `core` at {} takes `c-standard` from its workspace, but no directory above it has a `cabin.toml` with a `[workspace]` table",
                manifest.display()
            )
        );
        // Nor does its consumer supply what its own workspace lacks.
        write(&dir, &[("lib", "[workspace]\nc-standard = \"c17\"\n")]);
        let error = load_with(&dir, "core", "lib/core").unwrap_err();
        assert_matches!(
            error,
            WorkspaceError::UnresolvedWorkspaceStandard { field: "cxx-standard", path, root, .. }
                if path == manifest
                    && root == canonicalize(&dir.path().join("lib/cabin.toml")).unwrap()
        );
    }

    #[test]
    fn an_excluded_package_does_not_inherit() {
        let dir = TempDir::new().unwrap();
        let lib = ROOT_17.replace(
            "[workspace]",
            r#"[workspace]
members = ["packages/*", "vendor", "vendor/our*"]
exclude = ["packages/o*", "vendor"]"#,
        );
        write(&dir, &[("lib", &lib)]);
        let root = dir.path().join("lib");
        for path in ["lib/packages/old", "lib/vendor", "lib/vendor/theirs"] {
            let excluded_by = canonicalize(&root.join("cabin.toml")).unwrap();
            assert_matches!(
                load_with(&dir, "core", path).unwrap_err(),
                WorkspaceError::NoWorkspaceToInheritFrom {
                    reason: NoWorkspace::Excluded(by),
                    ..
                } if by == excluded_by
            );
        }
        for path in ["lib/packages/new", "lib/vendor/ours", "lib/unlisted"] {
            assert_inherits(&load_with(&dir, "core", path).unwrap(), "core", &root, C17);
        }
        // A command that loads such a package itself has no workspace, as
        // everywhere else.
        assert_matches!(
            load_workspace(root.join("unlisted/cabin.toml")).unwrap_err(),
            WorkspaceError::NoWorkspaceToInheritFrom {
                reason: NoWorkspace::LoadedAlone,
                ..
            }
        );
        // The next workspace above may still have the package.
        write(&dir, &[("", ROOT_11)]);
        let graph = load_with(&dir, "core", "lib/packages/old").unwrap();
        assert_inherits(&graph, "core", dir.path(), C11);
    }

    #[cfg(unix)]
    #[test]
    fn a_member_behind_a_linked_manifest_is_not_excluded() {
        let dir = TempDir::new().unwrap();
        let lib = ROOT_17.replace(
            "[workspace]",
            r#"[workspace]
members = ["vendor/*", "alias", "old"]
exclude = ["vendor/*", "old"]"#,
        );
        write(&dir, &[("lib", &lib)]);
        for (link, package) in [("alias", "core"), ("old", "gone")] {
            let link = dir.child("lib").child(link);
            link.create_dir_all().unwrap();
            let target = format!("../vendor/{package}/cabin.toml");
            std::os::unix::fs::symlink(target, link.child("cabin.toml").path()).unwrap();
        }
        let graph = load_with(&dir, "core", "lib/vendor/core").unwrap();
        assert_inherits(&graph, "core", &dir.path().join("lib"), C17);
        // A link that is itself excluded makes nothing a member.
        assert_matches!(
            load_with(&dir, "core", "lib/vendor/gone").unwrap_err(),
            WorkspaceError::NoWorkspaceToInheritFrom {
                reason: NoWorkspace::Excluded(_),
                ..
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_root_that_another_user_can_write_is_passed_over() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let open = |path: &str| {
            let mode = std::fs::Permissions::from_mode(0o777);
            std::fs::set_permissions(dir.path().join(path), mode).unwrap();
        };
        for root in ["not TOML", ROOT_17] {
            write(&dir, &[("lib", root)]);
            open("lib");
            let refused = canonicalize(&dir.path().join("lib/cabin.toml")).unwrap();
            assert_matches!(
                load_with(&dir, "core", "lib/core").unwrap_err(),
                WorkspaceError::NoWorkspaceToInheritFrom {
                    reason: NoWorkspace::Untrusted(root),
                    ..
                } if root == refused
            );
        }
        // It hides no root further up.
        write(&dir, &[("", ROOT_11)]);
        let graph = load_with(&dir, "core", "lib/core").unwrap();
        assert_inherits(&graph, "core", dir.path(), C11);
        // A plain package is no root, so it is not what stands in the way.
        write(
            &dir,
            &[("lib", &package("lib", &[])), ("", &package("top", &[]))],
        );
        assert_matches!(
            load_with(&dir, "core", "lib/core").unwrap_err(),
            WorkspaceError::NoWorkspaceToInheritFrom {
                reason: NoWorkspace::Absent,
                ..
            }
        );
    }

    #[test]
    fn the_loaded_root_counts_whatever_its_file_is_called() {
        let dir = TempDir::new().unwrap();
        load_with(&dir, "core", "app/unlisted").unwrap();
        let root = dir.path().join("app/dev.toml");
        std::fs::rename(dir.path().join("app/cabin.toml"), &root).unwrap();
        for beside in [&[][..], &[("app", ROOT_11)]] {
            write(&dir, beside);
            let graph = load_workspace(&root).unwrap();
            for name in ["main", "core"] {
                assert_inherits_from(&graph, name, &root, C23);
            }
        }
    }

    #[test]
    fn a_manifest_beside_the_loaded_one_speaks_for_itself() {
        let dir = TempDir::new().unwrap();
        let own = format!("{}\n{ROOT_11}", package("beside", &[]));
        let main = package("main", &[("beside", ".."), ("below", "../below")]);
        write(
            &dir,
            &[
                ("app", &own),
                ("app/main", &main),
                ("app/below", &package("below", &[])),
            ],
        );
        let beside = dir.path().join("app/cabin.toml");
        let root = dir.path().join("app/dev.toml");
        std::fs::write(&root, ROOT_23).unwrap();
        let graph = load_workspace(&root).unwrap();
        assert_inherits_from(&graph, "beside", &beside, C11);
        assert_inherits_from(&graph, "below", &root, C23);
        // It is not above the package beside it.
        write(&dir, &[("app", &package("beside", &[]))]);
        assert_matches!(
            load_workspace(&root).unwrap_err(),
            WorkspaceError::NoWorkspaceToInheritFrom {
                reason: NoWorkspace::Absent,
                ..
            }
        );
        // Without a workspace, it is no root for the packages below it.
        write(&dir, &[("app", &own)]);
        let plain = r#"[package]
name = "plain"
version = "0.1.0"

[dependencies]
below = { path = "below" }
"#;
        std::fs::write(&root, plain).unwrap();
        let graph = load_workspace(&root).unwrap();
        assert_inherits_from(&graph, "below", &beside, C11);
    }

    #[cfg(unix)]
    #[test]
    fn two_roots_in_one_directory_do_not_mix() {
        let dir = TempDir::new().unwrap();
        let own = format!("{}\n{ROOT_11}", package("zlib", &[]));
        write(
            &dir,
            &[("ports", ROOT_17), ("ports/png", &package("png", &[]))],
        );
        dir.child("ports/zlib.toml").write_str(&own).unwrap();
        dir.child("ports/zlib").create_dir_all().unwrap();
        let link = dir.path().join("ports/zlib/cabin.toml");
        std::os::unix::fs::symlink("../zlib.toml", link).unwrap();
        for (first, second) in [("png", "zlib"), ("zlib", "png")] {
            let main = format!(
                r#"[package]
name = "main"
version = "0.1.0"

[dependencies]
{first} = {{ path = "../ports/{first}" }}

[build-dependencies]
{second} = {{ path = "../ports/{second}" }}
"#
            );
            write(&dir, &[("app", &main)]);
            let graph = load_workspace(dir.path().join("app/cabin.toml")).unwrap();
            assert_inherits(&graph, "png", &dir.path().join("ports"), C17);
            assert_inherits_from(&graph, "zlib", &dir.path().join("ports/zlib.toml"), C11);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_root_that_the_command_loads_needs_no_other_trust() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        write(&dir, &[("app", ROOT_23)]);
        let mode = std::fs::Permissions::from_mode(0o777);
        std::fs::set_permissions(dir.path().join("app"), mode).unwrap();
        let graph = load_with(&dir, "core", "app/unlisted").unwrap();
        assert_inherits(&graph, "core", &dir.path().join("app"), C23);
    }
}
