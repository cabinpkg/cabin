use std::io;
use std::path::PathBuf;

use cabin_manifest::ManifestError;
use miette::Diagnostic;
use thiserror::Error;

/// Errors produced while loading a workspace, a single package, or its
/// transitive local path dependencies.
#[derive(Debug, Error, Diagnostic)]
pub enum WorkspaceError {
    /// No `cabin.toml` was found at the requested path.  Distinct
    /// from [`WorkspaceError::Io`] so the diagnostic layer can
    /// emit a single, deduplicated `manifest_not_found` report
    /// with help text instead of leaking the underlying
    /// `io::ErrorKind::NotFound` chain.
    #[error("could not find a Cabin workspace at {path}", path = path.display())]
    #[diagnostic(
        code(cabin::workspace::manifest_not_found),
        help(
            "run `cabin init` in the current directory to create a new package, or pass `--manifest-path <path>` to point at an existing `cabin.toml`"
        )
    )]
    ManifestNotFound { path: PathBuf },

    /// The manifest exists but Cabin could not read it.  Captures
    /// permission denied, `IsADirectory`, and similar failures -
    /// anything except plain `NotFound`, which uses
    /// [`WorkspaceError::ManifestNotFound`].
    #[error("could not read the Cabin manifest at {path}: {source}", path = path.display())]
    #[diagnostic(code(cabin::workspace::manifest_unreadable))]
    ManifestUnreadable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to read {path}: {source}", path = path.display())]
    #[diagnostic(code(cabin::workspace::load_failed))]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to load manifest at {path}: {source}", path = path.display())]
    #[diagnostic(code(cabin::workspace::load_failed))]
    Manifest {
        path: PathBuf,
        #[source]
        source: Box<ManifestError>,
    },

    #[error("manifest at {path} contains neither [package] nor [workspace]", path = path.display())]
    EmptyManifest { path: PathBuf },

    #[error(
        "local dependency {dep_name:?} expects a cabin.toml at {expected}, but no such file exists",
        expected = expected.display()
    )]
    LocalDependencyManifestMissing { dep_name: String, expected: PathBuf },

    #[error(
        "local dependency {dep_name:?} resolves to a workspace root at {path}, but path dependencies must point at a single package",
        path = path.display()
    )]
    LocalDependencyIsWorkspace { dep_name: String, path: PathBuf },

    #[error(
        "registry or patch package source {path} is a workspace root without [package]; it must be a single package",
        path = path.display()
    )]
    PackageSourceIsWorkspace { path: PathBuf },

    #[error(
        "dependency {dep_name:?} points to package {actual_name:?} at {path}; local dependency aliases are not supported",
        path = path.display()
    )]
    DependencyNameMismatch {
        dep_name: String,
        actual_name: String,
        path: PathBuf,
    },

    #[error("duplicate package name {name:?} in workspace (manifests: {first} and {second})",
        first = first.display(), second = second.display())]
    DuplicatePackageName {
        name: String,
        first: PathBuf,
        second: PathBuf,
    },

    #[error("package dependency cycle detected: {}", format_cycle(.0))]
    PackageDependencyCycle(Vec<String>),

    #[error(
        "workspace member pattern {pattern:?} does not match any directory containing a cabin.toml under {root}",
        root = root.display()
    )]
    WorkspaceMemberMissing { pattern: String, root: PathBuf },

    #[error(
        "{field} entry {pattern:?} in {root} is not supported; each component is a directory name or a glob of '*', '?' and '[...]' (for example: 'packages/*')",
        root = root.display()
    )]
    UnsupportedWorkspacePattern {
        field: &'static str,
        pattern: String,
        root: PathBuf,
    },

    #[error(
        "{field} entry {pattern:?} must be relative to the workspace root {root}; absolute paths and `..` components are rejected",
        root = root.display()
    )]
    WorkspacePatternEscapesRoot {
        field: &'static str,
        pattern: String,
        root: PathBuf,
    },

    #[error(
        "registry dependency {dep_name:?} declared by package {parent:?} is not in the resolved set"
    )]
    UnresolvedRegistryDependency { dep_name: String, parent: String },

    #[error(
        "registry package source {path} is named {actual_name:?} {actual_version}, but the resolver expected {name:?} {version}",
        path = path.display()
    )]
    RegistryPackageMismatch {
        name: String,
        version: String,
        actual_name: String,
        actual_version: String,
        path: PathBuf,
    },

    #[error(
        "dependency `{dep_name}` uses workspace = true under {table} in package `{parent}`, but [workspace.dependencies] of {root} does not define `{dep_name}`",
        root = root.display()
    )]
    UnresolvedWorkspaceDependency {
        dep_name: String,
        parent: String,
        table: String,
        root: PathBuf,
    },

    #[error(
        "package `{package}` at {path} sets `{field} = {{ workspace = true }}`, but the workspace root {root} does not declare `{field}` under `[workspace]`",
        path = path.display(),
        root = root.display()
    )]
    UnresolvedWorkspaceStandard {
        package: String,
        field: &'static str,
        path: PathBuf,
        root: PathBuf,
    },

    #[error(
        "package `{package}` at {path} sets `{field} = {{ workspace = true }}`, but the workspace root {root} does not declare `{field}` under `[workspace.package]`",
        path = path.display(),
        root = root.display()
    )]
    UnresolvedWorkspacePackageField {
        package: String,
        field: &'static str,
        path: PathBuf,
        root: PathBuf,
    },

    #[error(
        "package `{package}` at {path} takes {marker} from its workspace, but {reason}",
        path = path.display()
    )]
    #[diagnostic(help(
        "a package takes `workspace = true` values from its own workspace, never from that of a package that depends on it; write the values in the package's `cabin.toml`, or make it part of a workspace that declares them"
    ))]
    NoWorkspaceToInheritFrom {
        package: String,
        path: PathBuf,
        /// The first field or dependency that the package inherits.
        marker: String,
        reason: NoWorkspace,
    },

    /// A target's implementation standard lies outside its declared
    /// interface range (below the minimum or above the maximum).
    #[error("invalid manifest at {path}: {source}", path = path.display())]
    #[diagnostic(code(cabin::language::interface_standard_contradiction))]
    InterfaceStandardContradiction {
        path: PathBuf,
        #[source]
        source: cabin_core::InterfaceStandardContradiction,
    },

    #[error(
        "workspace default member `{member}` is not a workspace member; name a directory, or a glob for directories, that `members` includes and `exclude` does not remove"
    )]
    DefaultMemberNotInMembers { member: String },

    #[error(
        "workspace exclude pattern {pattern:?} does not match any remaining member under {root}",
        root = root.display()
    )]
    UnusedExcludePattern { pattern: String, root: PathBuf },

    #[error(
        "nested workspace at {path}: a workspace member must not declare its own [workspace] table",
        path = path.display()
    )]
    NestedWorkspace { path: PathBuf },

    #[error(
        "package `{name}` is not a member of this workspace; available members: {}",
        members.join(", ")
    )]
    PackageNotInWorkspace { name: String, members: Vec<String> },

    #[error("--exclude requires --workspace or --default-members")]
    ExcludeWithoutWorkspaceSelection,

    #[error("--default-members requires a workspace root")]
    DefaultMembersWithoutWorkspace,

    #[error("--default-members requires a non-empty `default-members` array in `[workspace]`")]
    NoDefaultMembers,

    #[error("the package selection is empty")]
    EmptyPackageSelection,

    #[error("cannot combine the requirements on `{name}` into one ({requirements}): {source}")]
    UncombinableRequirements {
        name: String,
        requirements: String,
        #[source]
        source: semver::Error,
    },

    #[error(
        "registry package source {path} declares package `{actual_name}`, but the resolver expected `{name}`",
        path = path.display()
    )]
    RegistryPackageNameMismatch {
        name: String,
        actual_name: String,
        path: PathBuf,
    },

    #[error(
        "nested workspace detected: nearest workspace is {nearest} but outer workspace is {outer}",
        nearest = nearest.display(),
        outer = outer.display()
    )]
    NestedWorkspaceDiscovery { nearest: PathBuf, outer: PathBuf },

    #[error(
        "package manifest {package} is not a member of the workspace at {root} that encloses it",
        package = package.display(),
        root = root.display()
    )]
    #[diagnostic(
        code(cabin::workspace::unclaimed_package),
        help(
            "add the package to `[workspace] members` (or, when a members glob already matches it, to `[workspace] exclude` so it builds standalone), or pass `--manifest-path` to select a manifest explicitly"
        )
    )]
    UnclaimedPackage { package: PathBuf, root: PathBuf },

    #[error(
        "manifest {root} found above {path} is owned by a different user, hard-linked, world-writable, a symlink, or cannot be inspected (the manifest, its `.cabin/config.toml`, or their directories)",
        path = path.display(),
        root = root.display()
    )]
    #[diagnostic(
        code(cabin::workspace::untrusted_root),
        help(
            "a discovered manifest is only honored when it has the same owner as the package (or directory) it was found above, its directory and `.cabin/config.toml` (when present) share that owner, and none of them is a symlink or, on Unix, world-writable; pass `--manifest-path` to select a manifest explicitly"
        )
    )]
    UntrustedWorkspaceRoot { path: PathBuf, root: PathBuf },

    #[error(
        "package `{package}` at {path} declares `[profile.*]` tables, but profile tables may only appear in the workspace root manifest",
        path = path.display()
    )]
    MemberDeclaresProfiles { package: String, path: PathBuf },

    #[error(
        "package `{package}` at {path} declares a `[toolchain]` table, but toolchain selection may only appear in the workspace root manifest",
        path = path.display()
    )]
    MemberDeclaresToolchain { package: String, path: PathBuf },

    #[error(
        "package `{package}` at {path} declares `[build] compiler-wrapper`, but compiler-wrapper settings may only appear in the workspace root manifest",
        path = path.display()
    )]
    MemberDeclaresCompilerWrapper { package: String, path: PathBuf },

    #[error(
        "package `{package}` at {path} declares a `[patch]` table, but patch declarations may only appear in the workspace root manifest",
        path = path.display()
    )]
    MemberDeclaresPatches { package: String, path: PathBuf },

    #[error(
        "registry package `{package}` at {path} declares a `path` dependency on `{dep_name}`, but a downloaded registry package may only depend on other packages by version",
        path = path.display()
    )]
    RegistryPackageDeclaresPathDependency {
        package: String,
        dep_name: String,
        path: PathBuf,
    },

    #[error(
        "registry package `{package}` at {path} sets `{field} = {{ workspace = true }}`, but registry package manifests must declare literal values",
        path = path.display()
    )]
    ExternalPackageDeclaresWorkspaceField {
        package: String,
        field: &'static str,
        path: PathBuf,
    },

    #[error(
        "registry package `{package}` at {path} declares `{dep_name} = {{ workspace = true }}`, but registry package manifests must declare literal dependency requirements",
        path = path.display()
    )]
    ExternalPackageDeclaresWorkspaceDependency {
        package: String,
        dep_name: String,
        path: PathBuf,
    },

    #[error(
        "patch for package `{package}` collides with a registry entry at {path}; remove the duplicate registry source or the patch declaration",
        path = path.display()
    )]
    PatchConflictsWithRegistry { package: String, path: PathBuf },

    #[error("dependency of `{consumer}`: {source}")]
    PatchRequirement {
        consumer: String,
        source: cabin_core::PatchValidationError,
    },
}

fn format_cycle(cycle: &[String]) -> String {
    cycle.join(" -> ")
}

/// Why a package that inherits has no workspace.
#[derive(Debug, Error)]
pub enum NoWorkspace {
    #[error("the command loads it without a workspace")]
    LoadedAlone,
    #[error("no directory above it has a `cabin.toml` with a `[workspace]` table")]
    Absent,
    #[error("the `[workspace]` of {} excludes it", .0.display())]
    Excluded(PathBuf),
    #[error(
        "{} is owned by a different user, hard-linked, world-writable, a symlink, or cannot be inspected (the manifest, its `.cabin/config.toml`, or their directories)",
        .0.display()
    )]
    Untrusted(PathBuf),
}
