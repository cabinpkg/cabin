//! Plan and execute the deletion list for `cabin clean`.
//!
//! The on-disk layout this module operates against is
//! [`crate::layout`]'s; the build directory's lock file is never
//! removed.
//!
//! Safety contract:
//!
//! - every safety check runs in [`plan_clean`], so an unsafe build
//!   directory never reaches [`execute_clean`];
//! - the plan only contains paths inside the resolved
//!   `build_dir`, and never a regular file directly in it: Cabin writes
//!   none there but its lock file and owner record, and claims a
//!   directory only while it holds no subdirectory (see
//!   [`crate::owner`]), so any other such file may predate the claim;
//! - paths are sorted so dry-run output is deterministic;
//! - `remove_dir_all` does not follow symlinks for entries
//!   inside the tree - it removes the link, not the target;
//! - containment is lexical, so the build directory and every
//!   directory between it and a removal must not be a symlink;
//!   [`plan_clean`] refuses such a link.  A process that swaps a
//!   directory for a link between that check and the removal can
//!   still redirect it, which needs write access to the build
//!   directory or the directory holding it.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use thiserror::Error;

use cabin_core::{PackageName, ProfileName};

/// What `cabin clean` should remove.
#[derive(Debug, Clone)]
pub enum CleanScope {
    /// Remove everything in the build directory but the regular files
    /// directly in it, such as its lock file (see
    /// [`crate::gc::BuildDirLock`]) and owner record (see
    /// [`crate::owner`]); with a `--target`, remove
    /// that platform's [`crate::layout::platform_dir`] instead.  Used
    /// when `cabin clean` selects no profile or package.
    Whole,
    /// Remove a single profile's [`crate::layout::profile_dir`].
    Profile(ProfileName),
    /// Remove the per-package output for one or more packages
    /// across one or more profiles.
    Packages {
        profiles: Vec<ProfileName>,
        packages: Vec<PackageName>,
    },
}

/// Inputs to [`plan_clean`].
#[derive(Debug, Clone)]
pub struct CleanRequest<'a> {
    /// Resolved absolute build directory.
    pub build_dir: &'a Path,
    /// Workspace root directory (manifest's parent).  Used by
    /// the safety check that refuses to clean the workspace
    /// itself.
    pub workspace_root: &'a Path,
    /// Manifest directories of every loaded package - single
    /// package or every workspace member.  Used to refuse a
    /// build directory that points at a package source tree.
    pub package_roots: &'a [PathBuf],
    /// Source files and source-owned directories that must not
    /// be contained by the build directory.  This lets in-tree
    /// build dirs like `<pkg>/build` keep working while rejecting
    /// dangerous settings such as `--build-dir src`.
    pub protected_source_paths: &'a [PathBuf],
    /// What to clean.
    pub scope: CleanScope,
    /// A `--target` platform: the scope applies to its
    /// [`crate::layout::platform_dir`] instead of the build machine's.
    pub target: Option<&'a cabin_core::TargetPlatform>,
}

/// Deterministic deletion plan: a sorted, deduplicated list of
/// existing paths inside `build_dir` that the executor will
/// remove.
#[derive(Debug, Clone)]
pub struct CleanPlan {
    /// Resolved build directory the plan operates against.
    pub build_dir: PathBuf,
    /// Sorted, existing paths to remove.  Each entry lives
    /// inside `build_dir` (see [`plan_clean`]'s contract).
    pub removals: Vec<PathBuf>,
}

/// Result of an [`execute_clean`] call.
#[derive(Debug, Clone, Default)]
pub struct CleanReport {
    /// Paths the executor removed.  May be a strict
    /// subset of [`CleanPlan::removals`] if a concurrent process
    /// removed an entry between planning and execution.
    pub removed: Vec<PathBuf>,
}

/// Errors produced while validating a clean request, planning
/// the deletion, or removing files.
#[derive(Debug, Error)]
pub enum CleanError {
    #[error("build directory path is empty")]
    EmptyBuildDir,

    #[error("refusing to clean root path {}", .0.display())]
    RootBuildDir(PathBuf),

    #[error("refusing to clean {}: it is or holds the home directory", .0.display())]
    HomeBuildDir(PathBuf),

    #[error("refusing to clean {}: it is or holds the workspace root; the build directory must point at a separate output directory", .0.display())]
    WorkspaceRootBuildDir(PathBuf),

    #[error("refusing to clean {}: it is or holds a package source directory; the build directory must point at a separate output directory", .0.display())]
    PackageRootBuildDir(PathBuf),

    #[error("refusing to clean build directory {} because it overlaps source file or directory {}", build_dir.display(), source_path.display())]
    SourcePathBuildDir {
        build_dir: PathBuf,
        source_path: PathBuf,
    },

    #[error("refusing to clean symlink {}; replace it with a real directory before re-running `cabin clean`", .0.display())]
    SymlinkBuildDir(PathBuf),

    #[error(
        "refusing to clean {} as profile `{profile}`: {} is a `--target` build Cabin wrote there \
         before it kept those under `{}`; remove {} yourself, or run `cabin clean` without \
         profile, package selection or target flags to empty the whole build directory",
        dir.display(),
        nested.display(),
        crate::layout::TARGETS_DIR,
        dir.display()
    )]
    PreviousTargetLayout {
        profile: ProfileName,
        dir: PathBuf,
        nested: PathBuf,
    },

    #[error("computed deletion path {} is not inside build directory {}", path.display(), build_dir.display())]
    PathEscapesBuildDir { path: PathBuf, build_dir: PathBuf },

    #[error("failed to remove {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Validate the request's safety guards and return a sorted,
/// deduplicated deletion plan.
///
/// Every path in the returned plan is an existing entry inside
/// `req.build_dir`.  The function reads the filesystem (metadata,
/// directory listings, canonicalization) but never modifies it.
///
/// # Errors
/// Returns a [`CleanError`] safety-guard variant when `build_dir`
/// is unsafe to delete: [`CleanError::EmptyBuildDir`],
/// [`CleanError::RootBuildDir`], [`CleanError::HomeBuildDir`],
/// [`CleanError::WorkspaceRootBuildDir`],
/// [`CleanError::PackageRootBuildDir`],
/// [`CleanError::SourcePathBuildDir`], or
/// [`CleanError::SymlinkBuildDir`] (also for a symlinked directory
/// between `build_dir` and a removal).  Also returns
/// [`CleanError::PreviousTargetLayout`] when a profile directory in
/// scope holds a `--target` build from before `.targets`,
/// [`CleanError::PathEscapesBuildDir`] if a computed deletion
/// candidate would fall outside `build_dir`, and [`CleanError::Io`]
/// if listing the build directory fails.
pub fn plan_clean(req: &CleanRequest<'_>) -> Result<CleanPlan, CleanError> {
    validate_safe_build_dir(
        req.build_dir,
        req.workspace_root,
        req.package_roots,
        req.protected_source_paths,
    )?;

    let root = crate::layout::platform_dir(req.build_dir, req.target);
    reject_linked_dirs(req.build_dir, &root)?;
    // A profile named like a triple shares its directory name with the
    // tree a `--target` build wrote before `.targets`; never remove that
    // tree as the profile's.
    let profile_dir = |profile: &ProfileName| {
        let dir = crate::layout::profile_dir(&root, profile);
        match crate::layout::previous_target_tree(&dir) {
            Some(nested) => Err(CleanError::PreviousTargetLayout {
                profile: profile.clone(),
                dir,
                nested,
            }),
            None => Ok(dir),
        }
    };
    let candidates = match &req.scope {
        // Under `--target` the triple's tree goes.
        CleanScope::Whole if req.target.is_none() => match std::fs::read_dir(&root) {
            Ok(entries) => entries
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<Result<_, _>>()
                .map_err(|source| CleanError::Io {
                    path: root.clone(),
                    source,
                })?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(source) => return Err(CleanError::Io { path: root, source }),
        },
        CleanScope::Whole => vec![root],
        CleanScope::Profile(profile) => vec![profile_dir(profile)?],
        CleanScope::Packages { profiles, packages } => {
            let mut out = Vec::with_capacity(profiles.len().saturating_mul(packages.len()));
            for profile in profiles {
                let profile_dir = profile_dir(profile)?;
                for pkg in packages {
                    // Both contexts, so clean removes exactly the
                    // directories the planner writes.
                    for build_context in [false, true] {
                        out.push(crate::layout::package_dir(&profile_dir, build_context, pkg));
                    }
                }
            }
            out
        }
    };

    for candidate in &candidates {
        if !is_within(candidate, req.build_dir) {
            return Err(CleanError::PathEscapesBuildDir {
                path: candidate.clone(),
                build_dir: req.build_dir.to_path_buf(),
            });
        }
        reject_linked_parents(req.build_dir, candidate)?;
    }

    // `symlink_metadata`, not `exists`: a dangling link is still removed.
    let mut existing: Vec<PathBuf> = candidates
        .into_iter()
        .filter(|p| {
            std::fs::symlink_metadata(p).is_ok_and(|meta| {
                // A file at packages/<scope>/<name> can be an executable of <scope>.
                !meta.is_file()
                    || (p.parent() != Some(req.build_dir)
                        && !matches!(req.scope, CleanScope::Packages { .. }))
            })
        })
        .collect();
    existing.sort();
    existing.dedup();

    Ok(CleanPlan {
        build_dir: req.build_dir.to_path_buf(),
        removals: existing,
    })
}

/// Remove every path in `plan.removals`.
///
/// Paths that disappeared between planning and execution
/// (concurrent removal by another process) are silently skipped:
/// the goal state - the path no longer existing - is already
/// satisfied.  Symbolic links inside the build tree are removed
/// as links rather than recursively followed.
///
/// # Errors
/// Returns [`CleanError::Io`] if querying a path's metadata
/// (`symlink_metadata`) fails for any reason other than the path
/// already being gone, or if removing a directory or file fails.
pub fn execute_clean(plan: &CleanPlan) -> Result<CleanReport, CleanError> {
    let mut removed = Vec::with_capacity(plan.removals.len());
    for path in &plan.removals {
        let metadata = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(CleanError::Io {
                    path: path.clone(),
                    source,
                });
            }
        };
        let removal = if metadata.is_dir() {
            retry_in_use(|| std::fs::remove_dir_all(path))
        } else {
            retry_in_use(|| std::fs::remove_file(path))
        };
        removal.map_err(|source| CleanError::Io {
            path: path.clone(),
            source,
        })?;
        removed.push(path.clone());
    }
    Ok(CleanReport { removed })
}

/// `remove`, tried again for two seconds when Windows reports a file in
/// use.  It keeps a program's file a moment longer than the program runs,
/// and a virus scanner may hold a file that was just written.
///
/// This rests on `io::Error::raw_os_error` and `Instant`, of which Verus
/// has no model, and assumes that the two codes can mean a use that
/// ends; where they do not, the error comes two seconds later.
/// `execute_waits_for_a_program_about_to_exit` covers a use that ends.
fn retry_in_use(remove: impl Fn() -> io::Result<()>) -> io::Result<()> {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let start = Instant::now();
    loop {
        match remove() {
            Err(err)
                if cfg!(windows)
                    && matches!(
                        err.raw_os_error(),
                        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
                    )
                    && start.elapsed() < Duration::from_secs(2) =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

/// Refuse a build directory that `cabin clean` - or a collection - must
/// not remove from: an empty path, the root, a directory that is or
/// holds the home directory, the workspace root, or a package root, a
/// directory overlapping declared sources, or a symlink.
///
/// # Errors
/// The matching [`CleanError`] safety-guard variant.
pub fn validate_safe_build_dir(
    build_dir: &Path,
    workspace_root: &Path,
    package_roots: &[PathBuf],
    protected_source_paths: &[PathBuf],
) -> Result<(), CleanError> {
    if build_dir.is_empty() {
        return Err(CleanError::EmptyBuildDir);
    }
    if build_dir.parent().is_none() {
        return Err(CleanError::RootBuildDir(build_dir.to_path_buf()));
    }
    if let Some(home) = home_dir()
        && holds(build_dir, &home)
    {
        return Err(CleanError::HomeBuildDir(build_dir.to_path_buf()));
    }
    if holds(build_dir, workspace_root) {
        return Err(CleanError::WorkspaceRootBuildDir(build_dir.to_path_buf()));
    }
    for root in package_roots {
        if holds(build_dir, root) {
            return Err(CleanError::PackageRootBuildDir(build_dir.to_path_buf()));
        }
    }
    for source_path in protected_source_paths {
        if overlaps_source_path(build_dir, source_path) {
            return Err(CleanError::SourcePathBuildDir {
                build_dir: build_dir.to_path_buf(),
                source_path: source_path.clone(),
            });
        }
    }
    // Rebuilt from its components: `link/` names the link's target.
    if let Ok(meta) = std::fs::symlink_metadata(build_dir.components().collect::<PathBuf>())
        && meta.file_type().is_symlink()
    {
        return Err(CleanError::SymlinkBuildDir(build_dir.to_path_buf()));
    }
    Ok(())
}

/// Whether `path` is `dir` or lies below it, as written or as the two
/// canonicalize, so that symlink-only spelling differences (macOS
/// exposes `/tmp/foo` as `/private/tmp/foo`) do not hide it.  A path
/// that cannot be canonicalized is compared as written only.
fn holds(dir: &Path, path: &Path) -> bool {
    path.starts_with(dir)
        || matches!(
            (cabin_fs::canonicalize(dir), cabin_fs::canonicalize(path)),
            (Ok(dir), Ok(path)) if path.starts_with(&dir)
        )
}

/// Refuse `dir`, or a directory between `build_dir` and `dir`, that is
/// a symlink: a path [`is_within`] a build directory that is not a link
/// (see [`validate_safe_build_dir`]) is guaranteed to lie inside it on
/// disk only when none of them is one.
fn reject_linked_dirs(build_dir: &Path, dir: &Path) -> Result<(), CleanError> {
    match dir
        .ancestors()
        .take_while(|dir| *dir != build_dir)
        .find(|dir| std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_symlink()))
    {
        Some(link) => Err(CleanError::SymlinkBuildDir(link.to_path_buf())),
        None => Ok(()),
    }
}

/// [`reject_linked_dirs`] for the directories above `path`; `path` itself
/// may be a link, which removal deletes without following.
fn reject_linked_parents(build_dir: &Path, path: &Path) -> Result<(), CleanError> {
    path.parent()
        .map_or(Ok(()), |parent| reject_linked_dirs(build_dir, parent))
}

/// Whether `candidate` is `base` itself or lives underneath
/// `base`.  Performed by component-wise matching so a sibling
/// directory whose name is a string prefix of `base` does not
/// accidentally pass the check.
fn is_within(candidate: &Path, base: &Path) -> bool {
    candidate.starts_with(base)
}

/// As in `holds`, containment assumes paths stay put during the check.
/// Verus models neither `Path::starts_with` nor canonicalization.
/// `rejects_build_dir_inside_an_include_directory` covers both spellings.
fn overlaps_source_path(build_dir: &Path, source_path: &Path) -> bool {
    let overlaps = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
    if overlaps(build_dir, source_path) {
        return true;
    }
    match (
        cabin_fs::canonicalize(build_dir),
        cabin_fs::canonicalize(source_path),
    ) {
        (Ok(dir), Ok(source)) => overlaps(&dir, &source),
        // Preserve the reverse check even if a lookup failed transiently.
        _ => holds(source_path, build_dir),
    }
}

/// Platform home directory for the destructive-operation guard.
/// `std::env::home_dir` honors `HOME` / `USERPROFILE` overrides but
/// still resolves the home through platform APIs when the variable
/// is unset, so an unset variable alone does not silently disable
/// the guard.
fn home_dir() -> Option<PathBuf> {
    std::env::home_dir()
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use predicates::prelude::*;
    use std::assert_matches;

    fn profile(name: &str) -> ProfileName {
        ProfileName::new(name.to_owned()).unwrap()
    }

    fn package(name: &str) -> PackageName {
        PackageName::new(name.to_owned()).unwrap()
    }

    fn populate_layout(build_dir: &assert_fs::fixture::ChildPath) {
        build_dir.child("dev/build.ninja").write_str("x").unwrap();
        build_dir
            .child("dev/packages/hello/hello")
            .write_str("x")
            .unwrap();
        build_dir
            .child("dev/packages/util/libutil.a")
            .write_str("x")
            .unwrap();
        build_dir
            .child("dev/build-machine/packages/hello/hello")
            .write_str("x")
            .unwrap();
        build_dir
            .child("release/build.ninja")
            .write_str("x")
            .unwrap();
        build_dir
            .child("release/packages/hello/hello")
            .write_str("x")
            .unwrap();
    }

    fn req<'a>(
        build_dir: &'a Path,
        workspace_root: &'a Path,
        scope: CleanScope,
    ) -> CleanRequest<'a> {
        CleanRequest {
            build_dir,
            workspace_root,
            package_roots: &[],
            protected_source_paths: &[],
            scope,
            target: None,
        }
    }

    #[test]
    fn plan_whole_lists_everything_but_the_regular_files_in_the_build_dir() {
        let tmp = TempDir::new().unwrap();
        let build_dir = tmp.child("build");
        populate_layout(&build_dir);
        // A claimed directory may have held files of its own.
        for file in [
            crate::gc::LOCK_FILENAME,
            crate::owner::OWNER_FILENAME,
            ".gitignore",
            "notes.txt",
            "fast",
        ] {
            build_dir.child(file).write_str("").unwrap();
        }
        build_dir
            .child(".cabin-gc/state.json")
            .write_str("{}")
            .unwrap();
        let plan = plan_clean(&req(build_dir.path(), tmp.path(), CleanScope::Whole)).unwrap();
        assert_eq!(
            plan.removals,
            vec![
                build_dir.child(".cabin-gc").to_path_buf(),
                build_dir.child("dev").to_path_buf(),
                build_dir.child("release").to_path_buf(),
            ]
        );
        let plan = plan_clean(&req(
            build_dir.path(),
            tmp.path(),
            CleanScope::Profile(profile("fast")),
        ))
        .unwrap();
        assert!(plan.removals.is_empty(), "{:?}", plan.removals);
    }

    #[cfg(unix)]
    #[test]
    fn plan_whole_lists_a_dangling_link() {
        let tmp = TempDir::new().unwrap();
        let build_dir = tmp.child("build");
        build_dir.create_dir_all().unwrap();
        std::os::unix::fs::symlink(tmp.child("gone"), build_dir.child("link")).unwrap();
        let plan = plan_clean(&req(build_dir.path(), tmp.path(), CleanScope::Whole)).unwrap();
        assert_eq!(plan.removals, vec![build_dir.child("link").to_path_buf()]);
    }

    #[test]
    fn plan_profile_lists_only_that_profile() {
        let tmp = TempDir::new().unwrap();
        let build_dir = tmp.child("build");
        populate_layout(&build_dir);
        let plan = plan_clean(&req(
            build_dir.path(),
            tmp.path(),
            CleanScope::Profile(profile("dev")),
        ))
        .unwrap();
        assert_eq!(plan.removals, vec![build_dir.path().join("dev")]);
    }

    #[test]
    fn plan_packages_includes_each_existing_path() {
        let tmp = TempDir::new().unwrap();
        let build_dir = tmp.child("build");
        populate_layout(&build_dir);
        let plan = plan_clean(&req(
            build_dir.path(),
            tmp.path(),
            CleanScope::Packages {
                profiles: vec![profile("dev"), profile("release")],
                packages: vec![package("hello")],
            },
        ))
        .unwrap();
        let expected = {
            let mut v = vec![
                build_dir.path().join("dev").join("packages").join("hello"),
                build_dir
                    .path()
                    .join("dev")
                    .join("build-machine")
                    .join("packages")
                    .join("hello"),
                build_dir
                    .path()
                    .join("release")
                    .join("packages")
                    .join("hello"),
            ];
            v.sort();
            v
        };
        assert_eq!(plan.removals, expected);
    }

    #[test]
    fn scoped_package_clean_preserves_a_bare_package_executable() {
        let tmp = TempDir::new().unwrap();
        let build = tmp.child("build");
        build
            .child("dev/packages/hello/tool")
            .write_str("exe")
            .unwrap();
        let scoped = build.child("release/packages/hello/tool");
        scoped.child("libtool.a").write_str("archive").unwrap();
        let plan = plan_clean(&req(
            build.path(),
            tmp.path(),
            CleanScope::Packages {
                profiles: vec![profile("dev"), profile("release")],
                packages: vec![package("hello/tool")],
            },
        ))
        .unwrap();
        assert_eq!(plan.removals, vec![scoped.to_path_buf()]);
    }

    #[test]
    fn plan_skips_missing_candidates() {
        let tmp = TempDir::new().unwrap();
        let build_dir = tmp.child("build");
        // build dir does not exist.
        let plan = plan_clean(&req(build_dir.path(), tmp.path(), CleanScope::Whole)).unwrap();
        assert!(plan.removals.is_empty());
    }

    #[test]
    fn plan_is_deterministic_and_deduplicated() {
        let tmp = TempDir::new().unwrap();
        let build_dir = tmp.child("build");
        populate_layout(&build_dir);
        let plan = plan_clean(&req(
            build_dir.path(),
            tmp.path(),
            CleanScope::Packages {
                profiles: vec![profile("release"), profile("dev"), profile("dev")],
                packages: vec![package("hello"), package("hello")],
            },
        ))
        .unwrap();
        let mut sorted = plan.removals.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(plan.removals, sorted);
    }

    #[test]
    fn execute_removes_planned_paths() {
        let tmp = TempDir::new().unwrap();
        let build_dir = tmp.child("build");
        populate_layout(&build_dir);
        let plan = plan_clean(&req(build_dir.path(), tmp.path(), CleanScope::Whole)).unwrap();
        let report = execute_clean(&plan).unwrap();
        assert_eq!(report.removed.len(), 2);
        build_dir.child("dev").assert(predicate::path::missing());
        build_dir
            .child("release")
            .assert(predicate::path::missing());
    }

    #[cfg(windows)]
    #[test]
    fn execute_waits_for_a_program_about_to_exit() {
        use std::process::{Command, Stdio};

        let tmp = TempDir::new().unwrap();
        let build_dir = tmp.child("build");
        populate_layout(&build_dir);
        let program = build_dir.child("dev/packages/hello/hello.exe");
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        std::fs::copy(system.join(r"System32\sort.exe"), program.path()).unwrap();
        // It runs until its standard input ends, which `wait` closes.
        let mut running = Command::new(program.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        assert!(std::fs::remove_file(program.path()).is_err());
        let exit = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            running.wait().unwrap();
        });
        let plan = plan_clean(&req(build_dir.path(), tmp.path(), CleanScope::Whole)).unwrap();
        execute_clean(&plan).unwrap();
        exit.join().unwrap();
        build_dir.child("dev").assert(predicate::path::missing());
    }

    #[test]
    fn retry_stops_at_the_first_unrelated_error() {
        // Only Windows retries access denied (5) and sharing violations (32).
        for code in [5, 32] {
            let errors = std::cell::RefCell::new([code, 2].into_iter());
            let err = retry_in_use(|| {
                let next = errors.borrow_mut().next().expect("retried file not found");
                Err(io::Error::from_raw_os_error(next))
            })
            .unwrap_err();
            let expected = if cfg!(windows) { 2 } else { code };
            assert_eq!(err.raw_os_error(), Some(expected));
        }
    }

    #[cfg(windows)]
    fn deny_delete(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt as _;

        std::fs::File::options()
            .read(true)
            .share_mode(1 | 2) // FILE_SHARE_READ | FILE_SHARE_WRITE
            .open(path)
            .unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn retry_removes_a_file_after_a_sharing_violation() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.child("main.obj");
        file.touch().unwrap();
        let held = std::cell::Cell::new(Some(deny_delete(file.path())));

        retry_in_use(|| {
            let result = std::fs::remove_file(file.path());
            if held.take().is_some() {
                assert_matches!(&result, Err(err) if err.raw_os_error() == Some(32));
            }
            result
        })
        .unwrap();
        file.assert(predicate::path::missing());
    }

    #[cfg(windows)]
    #[test]
    fn execute_reports_a_persistent_sharing_violation_after_the_retry_limit() {
        let tmp = TempDir::new().unwrap();
        let build = tmp.child("build");
        populate_layout(&build);
        let plan = plan_clean(&req(
            build.path(),
            tmp.path(),
            CleanScope::Profile(profile("dev")),
        ))
        .unwrap();
        let file = build.child("dev/build.ninja");
        let held = deny_delete(file.path());

        let (result, elapsed) = std::thread::scope(|scope| {
            let (sender, done) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let start = Instant::now();
                let result = execute_clean(&plan);
                let _ = sender.send((result, start.elapsed()));
            });
            // Release the handle even if a regression makes clean retry forever.
            let result = done.recv_timeout(Duration::from_secs(10));
            drop(held);
            result.expect("clean kept retrying")
        });
        assert!(elapsed >= Duration::from_secs(2), "{elapsed:?}");
        assert_matches!(
            result,
            Err(CleanError::Io { path, source })
                if path == build.child("dev").path() && source.raw_os_error() == Some(32)
        );
        file.assert("x");
        build.child("release/build.ninja").assert("x");
    }

    #[test]
    fn execute_tolerates_concurrent_removal() {
        let tmp = TempDir::new().unwrap();
        let build_dir = tmp.child("build");
        populate_layout(&build_dir);
        let plan = plan_clean(&req(build_dir.path(), tmp.path(), CleanScope::Whole)).unwrap();
        std::fs::remove_dir_all(build_dir.path()).unwrap();
        let report = execute_clean(&plan).unwrap();
        assert!(report.removed.is_empty());
    }

    #[test]
    fn rejects_root_build_dir() {
        let workspace = PathBuf::from("/tmp/x");
        let err = plan_clean(&req(Path::new("/"), &workspace, CleanScope::Whole)).unwrap_err();
        assert_matches!(err, CleanError::RootBuildDir(_));
    }

    #[test]
    fn rejects_empty_build_dir() {
        let workspace = PathBuf::from("/tmp/x");
        let err = plan_clean(&req(Path::new(""), &workspace, CleanScope::Whole)).unwrap_err();
        assert_matches!(err, CleanError::EmptyBuildDir);
    }

    #[test]
    fn rejects_workspace_root_build_dir() {
        let tmp = TempDir::new().unwrap();
        let err = plan_clean(&req(tmp.path(), tmp.path(), CleanScope::Whole)).unwrap_err();
        assert_matches!(err, CleanError::WorkspaceRootBuildDir(_));
    }

    #[test]
    fn rejects_package_root_build_dir() {
        let tmp = TempDir::new().unwrap();
        let pkg = tmp.child("pkg");
        pkg.create_dir_all().unwrap();
        let pkg_path = pkg.to_path_buf();
        let request = CleanRequest {
            build_dir: pkg.path(),
            workspace_root: tmp.path(),
            package_roots: std::slice::from_ref(&pkg_path),
            protected_source_paths: &[],
            scope: CleanScope::Whole,
            target: None,
        };
        let err = plan_clean(&request).unwrap_err();
        assert_matches!(err, CleanError::PackageRootBuildDir(_));
    }

    #[test]
    fn rejects_build_dir_above_the_workspace_or_a_package() {
        let tmp = TempDir::new().unwrap();
        let workspace = tmp.child("outer/ws");
        let package = tmp.child("libs/pkg");
        workspace.create_dir_all().unwrap();
        package.create_dir_all().unwrap();
        let outer = tmp.child("outer");
        let err = validate_safe_build_dir(outer.path(), workspace.path(), &[], &[]).unwrap_err();
        assert_matches!(err, CleanError::WorkspaceRootBuildDir(_));
        let packages = [package.to_path_buf()];
        let libs = tmp.child("libs");
        let err =
            validate_safe_build_dir(libs.path(), workspace.path(), &packages, &[]).unwrap_err();
        assert_matches!(err, CleanError::PackageRootBuildDir(_));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_linked_spelling_of_a_directory_above_the_workspace() {
        let tmp = TempDir::new().unwrap();
        let workspace = tmp.child("outer/ws");
        workspace.create_dir_all().unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(tmp.child("outer").path(), &link).unwrap();
        let err = validate_safe_build_dir(&link, workspace.path(), &[], &[]).unwrap_err();
        assert_matches!(err, CleanError::WorkspaceRootBuildDir(_));
    }

    #[test]
    fn rejects_build_dir_above_the_home_directory() {
        // Only the check runs: nothing is listed or removed.  A home
        // directly below the root is refused as the root instead.
        let Some(above) = home_dir().and_then(|home| Some(home.parent()?.to_path_buf())) else {
            return;
        };
        if above.parent().is_none() {
            return;
        }
        let workspace = TempDir::new().unwrap();
        let err = validate_safe_build_dir(&above, workspace.path(), &[], &[]).unwrap_err();
        assert_matches!(err, CleanError::HomeBuildDir(_));
    }

    #[test]
    fn rejects_build_dir_that_contains_source_path() {
        let tmp = TempDir::new().unwrap();
        let build_dir = tmp.child("pkg/src");
        let source = build_dir.child("main.cc");
        source.write_str("int main(){return 0;}").unwrap();
        let source_path = source.to_path_buf();
        let request = CleanRequest {
            build_dir: build_dir.path(),
            workspace_root: tmp.path(),
            package_roots: &[],
            protected_source_paths: std::slice::from_ref(&source_path),
            scope: CleanScope::Whole,
            target: None,
        };
        let err = plan_clean(&request).unwrap_err();
        assert_matches!(err, CleanError::SourcePathBuildDir { .. });
    }

    #[test]
    fn rejects_build_dir_inside_an_include_directory() {
        let tmp = TempDir::new().unwrap();
        let include = tmp.child("include");
        let build = include.child("build");
        let check = |source| {
            let err =
                validate_safe_build_dir(build.path(), tmp.path(), &[], &[source]).unwrap_err();
            assert_matches!(err, CleanError::SourcePathBuildDir { .. });
        };

        // The literal spelling protects the directory even before it exists.
        check(include.to_path_buf());

        build.create_dir_all().unwrap();
        let other = tmp.child("other");
        other.create_dir_all().unwrap();
        check(other.path().join("..").join("include"));

        #[cfg(unix)]
        {
            let alias = tmp.path().join("alias");
            std::os::unix::fs::symlink(include.path(), &alias).unwrap();
            check(alias);
        }
    }

    #[test]
    fn rejects_build_dir_overlapping_source_by_divergent_spelling() {
        // The `..` segment stands in for the Windows 8.3 short-name and
        // macOS `/private/tmp` spellings that only the canonicalized
        // check in `overlaps_source_path` catches.
        let tmp = TempDir::new().unwrap();
        let source = tmp.child("pkg/src/main.cc");
        source.write_str("int main(){return 0;}").unwrap();
        tmp.child("pkg/extra").create_dir_all().unwrap();
        let source_path = source.to_path_buf();
        // `pkg/extra/../src` only equals `pkg/src` after canonicalization.
        let build_dir = tmp.path().join("pkg").join("extra").join("..").join("src");
        let request = CleanRequest {
            build_dir: &build_dir,
            workspace_root: tmp.path(),
            package_roots: &[],
            protected_source_paths: std::slice::from_ref(&source_path),
            scope: CleanScope::Whole,
            target: None,
        };
        let err = plan_clean(&request).unwrap_err();
        assert_matches!(err, CleanError::SourcePathBuildDir { .. });
    }

    /// `cabin clean --target <triple> -p <pkg>` removes the package
    /// from both contexts of that triple's tree and nothing native.
    #[test]
    fn plan_packages_under_a_target_stays_in_its_tree() {
        let tmp = TempDir::new().unwrap();
        let build = tmp.child("build");
        populate_layout(&build);
        let triple = "riscv64-unknown-linux-gnu";
        for path in [
            "dev/packages/hello/hello",
            "dev/build-machine/packages/hello/hello",
            "dev/packages/util/libutil.a",
        ] {
            build
                .child(format!(".targets/{triple}/{path}"))
                .write_str("x")
                .unwrap();
        }
        let platform = cabin_core::TargetPlatform::from_triple(triple).unwrap();
        let mut request = req(
            build.path(),
            tmp.path(),
            CleanScope::Packages {
                profiles: vec![profile("dev")],
                packages: vec![package("hello")],
            },
        );
        request.target = Some(&platform);
        let targets = build.child(format!(".targets/{triple}/dev"));
        assert_eq!(
            plan_clean(&request).unwrap().removals,
            vec![
                targets.child("build-machine/packages/hello").to_path_buf(),
                targets.child("packages/hello").to_path_buf(),
            ]
        );
    }

    #[test]
    fn a_profile_named_like_a_triple_and_that_triple_clean_apart() {
        let tmp = TempDir::new().unwrap();
        let build = tmp.child("build");
        let triple = "x86_64-unknown-linux-gnu";
        build
            .child(format!("{triple}/build.ninja"))
            .write_str("x")
            .unwrap();
        build
            .child(format!("{triple}/packages/app/app"))
            .write_str("x")
            .unwrap();
        build
            .child(format!(".targets/{triple}/{triple}/packages/app/app"))
            .write_str("x")
            .unwrap();
        build
            .child(format!(".targets/{triple}/dev/packages/app/app"))
            .write_str("x")
            .unwrap();
        let platform = cabin_core::TargetPlatform::from_triple(triple).unwrap();

        let native = plan_clean(&req(
            build.path(),
            tmp.path(),
            CleanScope::Profile(profile(triple)),
        ))
        .unwrap();
        assert_eq!(native.removals, vec![build.child(triple).to_path_buf()]);

        let mut cross = req(
            build.path(),
            tmp.path(),
            CleanScope::Profile(profile(triple)),
        );
        cross.target = Some(&platform);
        assert_eq!(
            plan_clean(&cross).unwrap().removals,
            vec![
                build
                    .child(format!(".targets/{triple}/{triple}"))
                    .to_path_buf()
            ]
        );
        let mut cross = req(build.path(), tmp.path(), CleanScope::Whole);
        cross.target = Some(&platform);
        assert_eq!(
            plan_clean(&cross).unwrap().removals,
            vec![build.child(format!(".targets/{triple}")).to_path_buf()]
        );
    }

    #[test]
    fn a_target_tree_from_before_targets_is_not_cleaned_as_a_profile() {
        let tmp = TempDir::new().unwrap();
        let build = tmp.child("build");
        let triple = "aarch64-unknown-linux-gnu";
        build
            .child(format!("{triple}/dev/build.ninja"))
            .write_str("x")
            .unwrap();
        build
            .child(format!("{triple}/dev/packages/app/app"))
            .write_str("x")
            .unwrap();
        for scope in [
            CleanScope::Profile(profile(triple)),
            CleanScope::Packages {
                profiles: vec![profile("dev"), profile(triple)],
                packages: vec![package("app")],
            },
        ] {
            let err = plan_clean(&req(build.path(), tmp.path(), scope)).unwrap_err();
            assert_matches!(
                &err,
                CleanError::PreviousTargetLayout { dir, nested, .. }
                    if *dir == build.child(triple).path() && *nested == build.child(format!("{triple}/dev")).path(),
                "{err}"
            );
        }
        // Emptying the whole build directory still reaches it.
        let whole = plan_clean(&req(build.path(), tmp.path(), CleanScope::Whole)).unwrap();
        assert_eq!(whole.removals, vec![build.child(triple).to_path_buf()]);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_build_dir() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.child("real");
        target
            .child("x86_64-pc-linux-gnu")
            .create_dir_all()
            .unwrap();
        let link = tmp.child("link");
        std::os::unix::fs::symlink(target.path(), link.path()).unwrap();
        for spelling in [link.to_path_buf(), link.join(""), link.join(".")] {
            let err = plan_clean(&req(&spelling, tmp.path(), CleanScope::Whole)).unwrap_err();
            assert_matches!(err, CleanError::SymlinkBuildDir(_));
        }
        // Narrowing to one triple's tree still checks the build dir,
        // `.targets`, and the triple's own directory.
        let x86 = cabin_core::TargetPlatform::from_triple("x86_64-pc-linux-gnu").unwrap();
        let mut narrowed = req(link.path(), tmp.path(), CleanScope::Whole);
        narrowed.target = Some(&x86);
        let err = plan_clean(&narrowed).unwrap_err();
        assert_matches!(err, CleanError::SymlinkBuildDir(_));
        let arm = cabin_core::TargetPlatform::from_triple("aarch64-unknown-linux-gnu").unwrap();
        let build = tmp.child("build");
        build.child(".targets").create_dir_all().unwrap();
        std::os::unix::fs::symlink(
            target.path(),
            build.child(".targets/aarch64-unknown-linux-gnu").path(),
        )
        .unwrap();
        let mut narrowed = req(build.path(), tmp.path(), CleanScope::Whole);
        narrowed.target = Some(&arm);
        let err = plan_clean(&narrowed).unwrap_err();
        assert_matches!(
            &err,
            CleanError::SymlinkBuildDir(dir) if dir.ends_with("aarch64-unknown-linux-gnu")
        );
        let linked = tmp.child("linked");
        linked.create_dir_all().unwrap();
        std::os::unix::fs::symlink(target.path(), linked.child(".targets").path()).unwrap();
        let mut narrowed = req(linked.path(), tmp.path(), CleanScope::Whole);
        narrowed.target = Some(&x86);
        let err = plan_clean(&narrowed).unwrap_err();
        assert_matches!(&err, CleanError::SymlinkBuildDir(dir) if dir.ends_with(".targets"));
    }

    /// An outside tree shaped like the one a package-scoped clean of
    /// `hello` removes, so a removal that escapes lands on `keep`.
    #[cfg(unix)]
    fn outside_package_tree(tmp: &TempDir) -> assert_fs::fixture::ChildPath {
        let outside = tmp.child("outside");
        outside.child("packages/hello/keep").write_str("x").unwrap();
        outside
    }

    #[cfg(unix)]
    #[test]
    fn package_clean_refuses_a_linked_directory_above_the_package() {
        let dev_hello = || CleanScope::Packages {
            profiles: vec![profile("dev")],
            packages: vec![package("hello")],
        };
        for (link, target) in [
            ("dev", ""),
            ("dev/packages", "packages"),
            ("dev/build-machine", ""),
        ] {
            let tmp = TempDir::new().unwrap();
            let outside = outside_package_tree(&tmp);
            let build = tmp.child("build");
            populate_layout(&build);
            std::fs::remove_dir_all(build.child(link).path()).unwrap();
            std::os::unix::fs::symlink(outside.child(target).path(), build.child(link).path())
                .unwrap();
            let err = plan_clean(&req(build.path(), tmp.path(), dev_hello())).unwrap_err();
            assert_matches!(
                &err,
                CleanError::SymlinkBuildDir(dir) if dir.ends_with(link),
                "{link}: {err:?}"
            );
            outside
                .child("packages/hello/keep")
                .assert(predicate::path::exists());
        }
    }
}
