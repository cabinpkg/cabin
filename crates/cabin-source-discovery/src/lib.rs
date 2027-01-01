//! Reusable C/C++ source / header discovery for Cabin
//! developer tools.
//!
//! The current consumers are `cabin fmt` and `cabin tidy`.
//! The interface stays narrow so each command can share the
//! same walker, exclusion policy, and deterministic ordering
//! without re-implementing any of it.
//!
//! The walker:
//!
//! - honors VCS ignore rules (`.gitignore`, `.ignore`) by default
//!   via the `ignore` crate; callers may disable this with
//!   [`SourceDiscoveryRequest::respect_vcs_ignore`];
//! - excludes a fixed set of well-known build / cache / tooling
//!   directories (see `BUILTIN_EXCLUDED_DIR_NAMES`);
//! - accepts caller-supplied files and directories to leave out,
//!   such as the arguments of the `--exclude` CLI flag, the resolved
//!   build directory, and the manifest directories of packages that
//!   are not selected, so a walk from package A does not pick up the
//!   sources of an unselected package B below it;
//! - returns absolute paths, sorted, so their order depends on
//!   neither the platform nor the walk.
//!
//! Only files whose extension matches the recognized C/C++
//! source or header set (`RECOGNIZED_EXTENSIONS`) are returned.

#![deny(missing_docs)]
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use miette::Diagnostic;
use thiserror::Error;

/// Input shape for [`discover_sources`].
#[derive(Debug, Clone)]
pub struct SourceDiscoveryRequest {
    /// Absolute directory to walk.
    pub root: PathBuf,

    /// Absolute paths to leave out.  A directory leaves out every
    /// descendant too; a file, only itself.  A relative entry yields
    /// [`SourceDiscoveryError::ExcludeNotAbsolute`].
    pub excluded: Vec<PathBuf>,

    /// When `true` (the default of the commands) the walker
    /// honors `.gitignore`, `.ignore`, parent-directory
    /// ignore files, and global git excludes.  When `false`
    /// (the `--no-ignore-vcs` flag) every VCS ignore rule is
    /// disabled but hidden entries, the builtin directory names
    /// (`.git`, build / cache directories), and the caller-supplied
    /// excludes remain in force.
    pub respect_vcs_ignore: bool,
}

/// Errors surfaced by the walker.
///
/// The walker bails on the first hard error - e.g. an invalid
/// `excluded` entry - so the orchestration layer can
/// render a single actionable diagnostic instead of a noisy
/// per-entry list.
#[derive(Debug, Error, Diagnostic)]
pub enum SourceDiscoveryError {
    /// [`SourceDiscoveryRequest::excluded`] contained a
    /// relative path.  The caller is expected to absolutize
    /// excludes before invoking the walker; this error catches a
    /// bypass of that rule.
    #[error("source discovery failed: exclude path must be absolute: {path}")]
    #[diagnostic(code(cabin::source_discovery::error))]
    ExcludeNotAbsolute {
        /// The offending exclude entry, rendered as the caller
        /// supplied it.
        path: String,
    },

    /// An `--exclude` argument names no file or directory, such as a
    /// package name, which `cabin build --exclude` takes.  Ignoring it
    /// would leave in the files that the caller meant to exclude.
    #[error("excluded path not found: {path}")]
    #[diagnostic(
        code(cabin::source_discovery::error),
        help("`--exclude` takes a file or a directory here, not a package name")
    )]
    ExcludeNotFound {
        /// The offending argument, taken against the `base` of
        /// [`resolve_excludes`].
        path: String,
    },

    /// `ignore` returned an I/O error walking the tree.  The
    /// underlying error is preserved so callers can render it
    /// verbatim.
    #[error("source discovery failed: {0}")]
    #[diagnostic(code(cabin::source_discovery::error))]
    Walk(#[from] ignore::Error),
}

/// `paths`, the `--exclude` arguments of a command, as
/// [`SourceDiscoveryRequest::excluded`]: relative ones are taken
/// against `base`.
///
/// Whether a path is there is up to the filesystem, which Verus has no
/// model of; the `--exclude` tests of `cabin fmt` and `cabin tidy` cover it.
///
/// # Errors
/// Returns [`SourceDiscoveryError::ExcludeNotFound`] for a path that is
/// not there or cannot be looked up.
pub fn resolve_excludes(
    base: &Path,
    paths: &[PathBuf],
) -> Result<Vec<PathBuf>, SourceDiscoveryError> {
    paths
        .iter()
        .map(|path| {
            let path = base.join(path);
            if path.exists() {
                Ok(path)
            } else {
                Err(SourceDiscoveryError::ExcludeNotFound {
                    path: path.display().to_string(),
                })
            }
        })
        .collect()
}

/// Discover every recognized C/C++ source or header file
/// under the root, applying the ignore rules, the built-in
/// exclusions and the caller's, and returning the result sorted by
/// absolute path.
///
/// Below the root, nothing is found through a symbolic link, nor in a
/// directory named in `BUILTIN_EXCLUDED_DIR_NAMES`.
///
/// Outside Verus, which has no model of the file system or of the
/// `ignore` walk.  Assumed is that, below the root, the walk visits
/// nothing through a link, leaves out what the ignore rules name and
/// every hidden entry that no `!` pattern of theirs brings back, asks
/// the filter about every other entry that it reaches, and visits the
/// entries of a directory by name, each with everything below it before
/// the next.  The tests of this module cover each of these, but of the
/// ignore rules only those of a `.gitignore` and a `.ignore` file in
/// the root.
///
/// # Errors
/// Returns [`SourceDiscoveryError::ExcludeNotAbsolute`] if an
/// `excluded` entry is relative, and propagates
/// [`SourceDiscoveryError::Walk`] (wrapping an [`ignore::Error`])
/// from the underlying tree walk.
pub fn discover_sources(
    request: &SourceDiscoveryRequest,
) -> Result<Vec<PathBuf>, SourceDiscoveryError> {
    if let Some(path) = request.excluded.iter().find(|path| !path.is_absolute()) {
        return Err(SourceDiscoveryError::ExcludeNotAbsolute {
            path: path.display().to_string(),
        });
    }

    // The walker yields entries under the root as the caller spells it,
    // but excludes are absolutized against the process working
    // directory, which on Windows can carry an 8.3 short name
    // (`RUNNER~1`), a `\\?\` verbatim prefix, or `/` separators that
    // the walked path does not.  Canonicalizing both sides collapses
    // those spellings so that a prefix test matches.
    let excluded: Vec<PathBuf> = request
        .excluded
        .iter()
        .map(cabin_fs::canonicalize_or_input)
        .collect();
    let is_excluded = move |path: &Path| {
        let canonical = cabin_fs::canonicalize_or_input(path);
        excluded.iter().any(|out| canonical.starts_with(out))
    };

    // The walker does not ask the filter below about the root itself
    // (`ignore` exempts depth 0).  Without this check it would read an
    // excluded root, and fail on one that it cannot read.
    if is_excluded(&request.root) {
        return Ok(Vec::new());
    }

    let vcs = request.respect_vcs_ignore;
    let mut builder = WalkBuilder::new(&request.root);
    builder
        .standard_filters(false)
        // Skip hidden entries with and without the VCS rules:
        // directories like `.cache` hold the state of tools, not
        // developer-edited source.  While the rules apply, an ignore
        // file can bring one back with a `!` pattern.
        .hidden(true)
        // Wire in VCS ignore handling only when the caller
        // asked for it.  When disabled, the walker still
        // skips the builtin directory name list below.
        .git_ignore(vcs)
        .git_exclude(vcs)
        .git_global(vcs)
        .ignore(vcs)
        .parents(vcs)
        // Visiting each directory's entries by name gives the paths
        // in their sorted order.
        .sort_by_file_name(std::ffi::OsStr::cmp);

    // Prune excluded directories instead of walking them and
    // filtering their files afterwards: descending into `build/`,
    // `node_modules/`, or an excluded vendor tree can be arbitrarily
    // expensive, and an unreadable entry inside one would fail the
    // whole walk for files the caller never asked about.  The walker
    // still lists the entries of such a directory itself.
    builder.filter_entry(move |entry| {
        // `is_excluded` resolves the path, so a symbolic link has to be
        // left out before: it may lead into an excluded tree.
        let wanted = entry.file_type().is_some_and(|kind| {
            if kind.is_dir() {
                !entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| BUILTIN_EXCLUDED_DIR_NAMES.contains(&name))
            } else {
                kind.is_file() && has_recognized_extension(entry.path())
            }
        });
        wanted && !is_excluded(entry.path())
    });

    let mut found = Vec::new();
    for entry in builder.build() {
        let entry = entry?;
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            // The walker's spelling, not the canonical one.
            found.push(entry.into_path());
        }
    }
    Ok(found)
}

/// Recognized C/C++ source and header extensions.
///
/// - C source: `.c`
/// - C++ source: `.cc`, `.cpp`, `.cxx`, `.c++`, `.C`
/// - C++ module source: `.cppm`, `.ccm`, `.cxxm`, `.c++m`, `.ixx`
/// - C/C++ headers: `.h`, `.hh`, `.hpp`, `.hxx`
///
/// Unlike the build planner, the directory walk skips `.m` and `.mm`
/// to avoid treating MATLAB, Octave and mind-map files as Objective-C.
pub(crate) const RECOGNIZED_EXTENSIONS: &[&str] = &[
    "c", "cc", "cpp", "cxx", "c++", "C", "cppm", "ccm", "cxxm", "c++m", "ixx", "h", "hh", "hpp",
    "hxx",
];

fn has_recognized_extension(path: &Path) -> bool {
    // Case-sensitive on the lower-case forms, with the
    // upper-case `.C` accepted for parity with
    // `cabin_core::classify_source` - `.C` is the POSIX
    // convention for a C++ translation unit.
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| RECOGNIZED_EXTENSIONS.contains(&ext))
}

/// Directory names whose contents are *always* excluded from
/// source discovery, at any depth below the root.  The names are
/// those of well-known build / cache / VCS state.  The name alone
/// decides, so sources kept in a directory with one of these names
/// are skipped too.
///
/// Three groups, all flattened into a single list:
/// - VCS state: `.git`, `.hg`, `.svn`, `.jj`, `.pijul`
/// - Build / output: `build`, `target`, `dist`, `out`, `.cabin`
/// - Third-party caches: `node_modules`, `.venv`, `__pycache__`
///
/// Callers do not need to repeat these names in
/// [`SourceDiscoveryRequest::excluded`]; the walker
/// applies them unconditionally.
pub(crate) const BUILTIN_EXCLUDED_DIR_NAMES: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".jj",
    ".pijul",
    "build",
    "target",
    "dist",
    "out",
    ".cabin",
    "node_modules",
    ".venv",
    "__pycache__",
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    use assert_fs::TempDir;
    use assert_fs::prelude::*;

    fn relative(root: &Path, files: &[PathBuf]) -> Vec<String> {
        files
            .iter()
            .map(|f| {
                f.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }

    fn request(root: &Path) -> SourceDiscoveryRequest {
        SourceDiscoveryRequest {
            root: root.to_path_buf(),
            excluded: Vec::new(),
            respect_vcs_ignore: true,
        }
    }

    #[test]
    fn finds_c_and_cpp_sources_and_headers() {
        let dir = TempDir::new().unwrap();
        for f in [
            "src/main.cc",
            "src/util.cpp",
            "src/legacy.cxx",
            "src/posix.C",
            "src/c_compat.c",
            "include/cabin/api.h",
            "include/cabin/api.hh",
            "include/cabin/api.hpp",
            "include/cabin/api.hxx",
        ] {
            dir.child(f).touch().unwrap();
        }

        let found = discover_sources(&request(dir.path())).unwrap();
        let names = relative(dir.path(), &found);
        assert_eq!(
            names,
            vec![
                "include/cabin/api.h",
                "include/cabin/api.hh",
                "include/cabin/api.hpp",
                "include/cabin/api.hxx",
                "src/c_compat.c",
                "src/legacy.cxx",
                "src/main.cc",
                "src/posix.C",
                "src/util.cpp",
            ]
        );
    }

    #[test]
    fn ignores_unknown_extensions() {
        let dir = TempDir::new().unwrap();
        dir.child("README.md").touch().unwrap();
        dir.child("src/main.rs").touch().unwrap();
        dir.child("src/matrix.m").touch().unwrap();
        dir.child("src/ideas.mm").touch().unwrap();
        dir.child("src/data.txt").touch().unwrap();
        dir.child("src/main.cc").touch().unwrap();

        let found = discover_sources(&request(dir.path())).unwrap();
        let names = relative(dir.path(), &found);
        assert_eq!(names, vec!["src/main.cc"]);
    }

    #[test]
    fn excludes_builtin_directories() {
        let dir = TempDir::new().unwrap();
        dir.child("src/main.cc").touch().unwrap();
        dir.child("build/cache.cc").touch().unwrap();
        dir.child("target/old.cc").touch().unwrap();
        dir.child("dist/staging.cc").touch().unwrap();
        dir.child("node_modules/dep.cc").touch().unwrap();
        dir.child(".git/oid.cc").touch().unwrap();
        dir.child(".cabin/state.cc").touch().unwrap();

        let found = discover_sources(&request(dir.path())).unwrap();
        let names = relative(dir.path(), &found);
        assert_eq!(names, vec!["src/main.cc"]);
    }

    #[test]
    fn excludes_caller_supplied_directories() {
        let dir = TempDir::new().unwrap();
        dir.child("src/main.cc").touch().unwrap();
        dir.child("vendor/dep/main.cc").touch().unwrap();
        dir.child("third_party/lib/main.cc").touch().unwrap();

        let mut req = request(dir.path());
        req.excluded.push(dir.path().join("vendor"));
        req.excluded.push(dir.path().join("third_party"));

        let found = discover_sources(&req).unwrap();
        let names = relative(dir.path(), &found);
        assert_eq!(names, vec!["src/main.cc"]);
    }

    #[test]
    fn root_equal_to_excluded_directory_yields_nothing() {
        let dir = TempDir::new().unwrap();
        dir.child("main.cc").touch().unwrap();
        dir.child("sub/other.cc").touch().unwrap();

        let mut req = request(dir.path());
        req.excluded.push(dir.path().to_path_buf());
        assert!(discover_sources(&req).unwrap().is_empty());
    }

    #[test]
    fn root_inside_excluded_directory_yields_nothing() {
        let dir = TempDir::new().unwrap();
        dir.child("vendored/pkg/main.cc").touch().unwrap();

        let mut req = request(&dir.path().join("vendored/pkg"));
        req.excluded.push(dir.path().join("vendored"));
        assert!(discover_sources(&req).unwrap().is_empty());
    }

    #[test]
    fn an_excluded_root_is_not_read() {
        let dir = TempDir::new().unwrap();
        let mut req = request(&dir.path().join("missing"));
        assert_matches!(discover_sources(&req), Err(SourceDiscoveryError::Walk(_)));

        req.excluded.push(req.root.clone());
        assert!(discover_sources(&req).unwrap().is_empty());
    }

    #[test]
    fn root_beneath_builtin_named_directory_is_walked() {
        // Only directories inside the walk are pruned by name: a
        // package that happens to be checked out under a directory
        // named `out` (or `dist`, `build`, ...) must still have its
        // sources discovered.
        let dir = TempDir::new().unwrap();
        dir.child("out/proj/src/main.cc").touch().unwrap();

        let root = dir.path().join("out").join("proj");
        let found = discover_sources(&request(&root)).unwrap();
        let names = relative(&root, &found);
        assert_eq!(names, vec!["src/main.cc"]);
    }

    #[cfg(unix)]
    #[test]
    fn excluded_trees_are_pruned_not_traversed() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        dir.child("src/main.cc").touch().unwrap();
        // One below a built-in exclusion, one below the caller's.
        let unreadable = ["build", "vendor"].map(|name| dir.path().join(name).join("unreadable"));
        let set_mode = |mode| {
            for path in &unreadable {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
            }
        };
        for path in &unreadable {
            std::fs::create_dir_all(path).unwrap();
        }
        set_mode(0o000);
        // Root reads through 0o000; the assertion is only
        // meaningful when the directories really are unreadable.
        if std::fs::read_dir(&unreadable[0]).is_ok() {
            set_mode(0o755);
            return;
        }

        let mut req = request(dir.path());
        req.excluded.push(dir.path().join("vendor"));
        let found = discover_sources(&req);
        set_mode(0o755);
        let names = relative(dir.path(), &found.unwrap());
        assert_eq!(names, vec!["src/main.cc"]);
    }

    #[test]
    fn hidden_entries_and_those_of_an_ignore_file_are_left_out() {
        let dir = TempDir::new().unwrap();
        dir.child(".ignore")
            .write_str("skipped.cc\n!.kept.cc\n")
            .unwrap();
        for f in [
            "main.cc",
            "skipped.cc",
            ".hidden.cc",
            ".kept.cc",
            ".cache/state.cc",
        ] {
            dir.child(f).touch().unwrap();
        }

        let mut req = request(dir.path());
        let found = discover_sources(&req).unwrap();
        assert_eq!(relative(dir.path(), &found), vec![".kept.cc", "main.cc"]);

        // Without the ignore rules, every hidden entry stays out.
        req.respect_vcs_ignore = false;
        let found = discover_sources(&req).unwrap();
        assert_eq!(relative(dir.path(), &found), vec!["main.cc", "skipped.cc"]);
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_are_not_sources() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        dir.child("src/main.cc").touch().unwrap();
        symlink("main.cc", dir.path().join("src/link.cc")).unwrap();
        symlink("src", dir.path().join("linked")).unwrap();

        let found = discover_sources(&request(dir.path())).unwrap();
        assert_eq!(relative(dir.path(), &found), vec!["src/main.cc"]);
    }

    #[test]
    fn excludes_caller_supplied_files() {
        let dir = TempDir::new().unwrap();
        dir.child("src/main.cc").touch().unwrap();
        dir.child("src/skip.cc").touch().unwrap();

        let mut req = request(dir.path());
        req.excluded.push(dir.path().join("src/skip.cc"));

        let found = discover_sources(&req).unwrap();
        let names = relative(dir.path(), &found);
        assert_eq!(names, vec!["src/main.cc"]);
    }

    #[test]
    fn respects_gitignore_by_default() {
        let dir = TempDir::new().unwrap();
        dir.child(".gitignore")
            .write_str("src/generated.cc\n")
            .unwrap();
        // Make this a git-ish tree so `ignore`'s git-aware
        // search activates without a real `.git` directory.
        dir.child(".git/HEAD")
            .write_str("ref: refs/heads/main\n")
            .unwrap();
        dir.child("src/main.cc").touch().unwrap();
        dir.child("src/generated.cc").touch().unwrap();

        let found = discover_sources(&request(dir.path())).unwrap();
        let names = relative(dir.path(), &found);
        assert_eq!(names, vec!["src/main.cc"]);
    }

    #[test]
    fn no_ignore_vcs_includes_gitignored_files() {
        let dir = TempDir::new().unwrap();
        dir.child(".gitignore")
            .write_str("src/generated.cc\n")
            .unwrap();
        dir.child(".git/HEAD")
            .write_str("ref: refs/heads/main\n")
            .unwrap();
        dir.child("src/main.cc").touch().unwrap();
        dir.child("src/generated.cc").touch().unwrap();

        let mut req = request(dir.path());
        req.respect_vcs_ignore = false;
        let found = discover_sources(&req).unwrap();
        let names = relative(dir.path(), &found);
        assert_eq!(names, vec!["src/generated.cc", "src/main.cc"]);
    }

    #[test]
    fn output_is_deterministically_sorted() {
        let dir = TempDir::new().unwrap();
        // Neither this order nor its reverse is the sorted one, since a
        // file system may list either.
        for f in ["a.cc", "z/last.cc", "a/first.cc", "a-b/second.cc"] {
            dir.child(f).touch().unwrap();
        }
        let found = discover_sources(&request(dir.path())).unwrap();
        let names = relative(dir.path(), &found);
        assert_eq!(
            names,
            vec!["a/first.cc", "a-b/second.cc", "a.cc", "z/last.cc"]
        );
        assert!(found.is_sorted());
    }

    #[test]
    fn relative_exclude_path_is_rejected() {
        let dir = TempDir::new().unwrap();
        let mut req = request(dir.path());
        req.excluded.push(PathBuf::from("src/main.cc"));
        let err = discover_sources(&req).unwrap_err();
        assert_matches!(err, SourceDiscoveryError::ExcludeNotAbsolute { .. });
    }
}
