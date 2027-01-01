use std::collections::BTreeSet;
use std::fs;
use std::io::{Cursor, Write};
use std::ops::Bound;
use std::path::{Path, PathBuf};

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use vstd::prelude::*;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, System, ZipWriter};

use crate::error::PackageError;

/// Conventional package-archive root entry.
pub const ROOT_MANIFEST_NAME: &str = "cabin.toml";

/// The names a package root's build script goes by; a root holds at
/// most one.
pub const BUILD_SCRIPT_NAMES: [&str; 2] = ["build.c", "build.cpp"];

const CREDENTIALS_FILE_NAME: &str = "credentials.toml";

/// The most entries a package archive holds.  [`build_zip`] refuses to
/// write more, and the extractor (`cabin-artifact`) and the registry
/// verifier's default (`cabin-registry-verify`) read this same value,
/// so an archive Cabin writes is never one they refuse for its count.
/// Headers alone are cheap to ship and expensive to materialize as
/// filesystem inodes, so the count is capped apart from any byte cap.
#[verus_verify]
pub const MAX_ENTRIES: usize = 10_000;

/// The most bytes one entry's path holds, shared as [`MAX_ENTRIES`]
/// is.  It also bounds directory nesting: every level costs at least
/// two bytes of path.
#[verus_verify]
pub const MAX_PATH_BYTES: usize = 256;

/// Directory names excluded at any depth. A submodule's sources remain
/// candidates even though the walk skips its Git metadata.
pub const EXCLUDED_DIR_NAMES: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".cabin",
    "build",
    "dist",
    "node_modules",
];

/// File names excluded from package archives by default.  Matched
/// anywhere in the tree.
const EXCLUDED_FILE_NAMES: &[&str] = &[
    ".DS_Store",
    "compile_commands.json",
    "build.ninja",
    "cabin-toolchain.json",
    "cabin.lock",
    CREDENTIALS_FILE_NAME,
];

/// One file slated for inclusion in a package archive.
#[derive(Debug, Clone)]
pub struct PackageFile {
    /// Relative path under the package root, with forward slashes.
    /// Matches the on-disk shape that `cabin-artifact` extracts back
    /// out: `cabin.toml` lives at the top, sources / headers below.
    pub rel_path: String,
    /// Absolute filesystem path the contents will be read from at
    /// archive time.
    pub abs_path: PathBuf,
}

/// Walk `root` and collect every file that should appear in the
/// package archive, applying the include / exclude policy and
/// rejecting unsupported entry types (symlinks, special files).
///
/// `exclude_dir`, when set, names one additional directory whose
/// contents must be omitted from the archive.  The walker compares
/// the absolute path of each descended directory against this
/// value and skips on equality.  Callers (notably `cabin package`)
/// pass the resolved `--output-dir` so a previous run's archive
/// living inside the package source tree does not leak into the
/// next archive.
///
/// A non-empty `include` (the manifest's `[package] include`) keeps
/// only the root manifest, the root build script, and the files at or
/// below a listed path, matched by exact spelling.  The walk never enters a directory
/// outside the list, so nothing inside one can refuse the package.
///
/// The returned list is sorted lexicographically by `rel_path` so
/// archive output is deterministic without callers having to sort
/// again.
///
/// # Errors
/// Returns [`PackageError::Io`] when reading a directory or querying
/// an entry's type fails, [`PackageError::NonUtf8Path`] for a
/// non-UTF-8 file name, [`PackageError::SymlinkNotSupported`] for a
/// symlink, [`PackageError::UnsupportedFileType`] for any entry that
/// is neither a regular file nor a directory,
/// [`PackageError::NonPortablePath`] for a non-portable component, and
/// [`PackageError::CaseConflictingPaths`] for two paths that collide
/// under case or Unicode normalization folding.
#[tracing::instrument(level = "debug", skip_all)]
pub fn collect_package_files(
    root: &Path,
    exclude_dir: Option<&Path>,
    include: &[Utf8PathBuf],
) -> Result<Vec<PackageFile>, PackageError> {
    collect(root, exclude_dir, (!include.is_empty()).then_some(include))
}

/// The files of the recipe of the package at `root`: its root
/// manifest, its root build script and the files at or below
/// `patches`, the paths its `[package.upstream]` declares, collected as
/// [`collect_package_files`] collects a listed path.  Nothing else
/// under `root` is read, so a file beside them can neither enter the
/// recipe nor refuse it.
///
/// # Errors
/// As [`collect_package_files`], for the entries it reads.
pub fn collect_recipe_files(
    root: &Path,
    patches: &[Utf8PathBuf],
) -> Result<Vec<PackageFile>, PackageError> {
    collect(root, None, Some(patches))
}

fn collect(
    root: &Path,
    exclude_dir: Option<&Path>,
    include: Option<&[Utf8PathBuf]>,
) -> Result<Vec<PackageFile>, PackageError> {
    let mut out = Vec::new();
    let include = include.map(IncludeSet::new);
    walk(root, root, exclude_dir, include.as_ref(), &mut out)?;
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    reject_case_conflicts(&out)?;
    Ok(out)
}

/// Reject a file set that a case-insensitive filesystem (macOS,
/// Windows) cannot materialize faithfully, mirroring the registry
/// verifier's `case_conflict` rule so a source tree that packages on a
/// case-sensitive host does not earn an asynchronous registry
/// rejection. Two forms collide: two entries whose paths fold to the
/// same string under [`cabin_core::upstream::collision_fold`] (`README`
/// and `readme`, `\u{df}` and `ss`, or a composed and a decomposed
/// `\u{e9}`), and a file whose name folds to a directory
/// component of another entry (`A` alongside `a/b`). The exact-match forms the
/// verifier also handles (`duplicate_path`, `path_conflict`) cannot
/// arise from a real directory tree, so only the case-folded forms are
/// checked here.
fn reject_case_conflicts(files: &[PackageFile]) -> Result<(), PackageError> {
    let mut folded: std::collections::HashMap<String, String> =
        std::collections::HashMap::with_capacity(files.len());
    for file in files {
        if let Some(existing) = folded.insert(
            cabin_core::upstream::collision_fold(&file.rel_path),
            file.rel_path.clone(),
        ) {
            return Err(PackageError::CaseConflictingPaths {
                first: existing,
                second: file.rel_path.clone(),
            });
        }
    }
    for file in files {
        for dir in directories_of(&file.rel_path) {
            if let Some(existing) = folded.get(&cabin_core::upstream::collision_fold(dir)) {
                return Err(PackageError::CaseConflictingPaths {
                    first: existing.clone(),
                    second: file.rel_path.clone(),
                });
            }
        }
    }
    Ok(())
}

/// The archive entry a target's declared `source` names, in the
/// forward-slash relative form the walk records: `.` dropped and an
/// internal `..` resolved against the component before it
/// (`src/../main.cc` -> `main.cc`), since staging archives the
/// resolved file.  The registry verifier matches sources to entries
/// through this same function.  `None` for a path that names no entry
/// inside the root (a root, a prefix, or an escaping `..`), which
/// `validate::validate_publishable` already rejects.
pub fn source_entry(source: &Utf8Path) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for component in source.components() {
        match component {
            Utf8Component::Normal(name) => parts.push(name),
            Utf8Component::CurDir => {}
            Utf8Component::ParentDir if parts.pop().is_some() => {}
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Reject the archive if `cabin.toml` is not at its root, as the
/// archive contract requires.
///
/// # Errors
/// Returns [`PackageError::ArchiveMissingManifest`] when no entry has
/// a `rel_path` equal to `cabin.toml`.
pub fn ensure_manifest_included(files: &[PackageFile]) -> Result<(), PackageError> {
    if !files.iter().any(|f| f.rel_path == ROOT_MANIFEST_NAME) {
        return Err(PackageError::ArchiveMissingManifest);
    }
    Ok(())
}

/// The build script of a package whose archive holds `paths`: its root
/// `build.c` or `build.cpp`.
///
/// # Errors
/// Returns [`PackageError::TwoBuildScripts`] when the archive holds
/// both.
pub fn build_script<'a>(
    paths: impl IntoIterator<Item = &'a str>,
) -> Result<Option<&'static str>, PackageError> {
    let mut found = None;
    for path in paths {
        if let Some(script) = BUILD_SCRIPT_NAMES
            .into_iter()
            .find(|script| path == *script)
            && found.replace(script).is_some()
        {
            return Err(PackageError::TwoBuildScripts);
        }
    }
    Ok(found)
}

/// Reject an `include` entry no collected file is at or below: it
/// would silently ship a package without the files it was meant to
/// carry (a header-only target declares no sources to catch it).
///
/// # Errors
/// Returns [`PackageError::IncludeMatchedNothing`] for the first such
/// entry.
pub fn ensure_include_matched(
    files: &[PackageFile],
    include: &[Utf8PathBuf],
) -> Result<(), PackageError> {
    let mut unmatched: BTreeSet<&str> = include.iter().map(|entry| entry.as_str()).collect();
    for file in files {
        for path in at_or_above(&file.rel_path) {
            unmatched.remove(path);
        }
    }
    match include
        .iter()
        .find(|entry| unmatched.contains(entry.as_str()))
    {
        Some(entry) => Err(PackageError::IncludeMatchedNothing(entry.to_string())),
        None => Ok(()),
    }
}

/// Build a deterministic `.zip` for `files`, following the strict
/// registry archive profile (`docs/archive-format.md`).
///
/// `manifest_substitute`, when `Some`, replaces the `cabin.toml`
/// entry's on-disk contents with the given bytes.  The staging layer
/// uses it to normalize `{ workspace = true }` markers into resolved
/// literals so the archived manifest is self-contained.
///
/// Determinism rules baked into this writer:
/// - entries are written in the order their `rel_path` was sorted
///   into (files only - directories are implied by the extractor);
/// - the 1980-01-01 default timestamp is pinned in both DOS fields;
/// - `System::Unix` overrides the writer's platform-dependent
///   version-made-by (DOS on Windows) so the same logical input
///   produces the same bytes regardless of host;
/// - `large_file(false)` keeps the zip64 extra field out, and the
///   writer emits no extra fields, so the container stays minimal.
///
/// Every option pin is load-bearing for byte-reproducibility; a
/// zip/flate2 version bump that changes the output must be a
/// deliberate regeneration.
///
/// # Errors
/// Returns [`PackageError::TooManyFiles`] for more than [`MAX_ENTRIES`]
/// files, [`PackageError::TooManyDirectories`] for paths that make more
/// than [`MAX_ENTRIES`] directories, [`PackageError::PathTooLong`] for a path over
/// [`MAX_PATH_BYTES`], [`PackageError::Io`] when a file's bytes cannot
/// be read, and [`PackageError::ArchiveWrite`] when writing an entry or
/// finishing the zip stream fails.
#[tracing::instrument(level = "debug", skip_all)]
pub fn build_zip(
    files: &[PackageFile],
    manifest_substitute: Option<&[u8]>,
) -> Result<Vec<u8>, PackageError> {
    if files.len() > MAX_ENTRIES {
        return Err(PackageError::TooManyFiles { count: files.len() });
    }
    if let Some(file) = files.iter().find(|f| f.rel_path.len() > MAX_PATH_BYTES) {
        return Err(PackageError::PathTooLong {
            path: file.rel_path.clone(),
        });
    }
    let directories: std::collections::HashSet<&str> = files
        .iter()
        .flat_map(|f| directories_of(&f.rel_path))
        .collect();
    if directories.len() > MAX_ENTRIES {
        return Err(PackageError::TooManyDirectories {
            count: directories.len(),
        });
    }
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(6))
        .last_modified_time(DateTime::default())
        .large_file(false)
        .system(System::Unix);
    for file in files {
        let bytes = match manifest_substitute {
            Some(substitute) if file.rel_path == ROOT_MANIFEST_NAME => substitute.to_vec(),
            _ => fs::read(&file.abs_path).map_err(|source| PackageError::Io {
                path: file.abs_path.clone(),
                source,
            })?,
        };
        writer
            .start_file(&file.rel_path, options)
            .map_err(zip_write_error)?;
        writer
            .write_all(&bytes)
            .map_err(PackageError::ArchiveWrite)?;
    }
    let cursor = writer.finish().map_err(zip_write_error)?;
    Ok(cursor.into_inner())
}

/// Map a `zip` writer failure into [`PackageError::ArchiveWrite`],
/// which wraps `io::Error`; the zip error's message is preserved.
fn zip_write_error(source: zip::result::ZipError) -> PackageError {
    PackageError::ArchiveWrite(std::io::Error::other(source))
}

/// Each directory above `path`, the topmost first.
fn directories_of(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(slash, _)| &path[..slash])
}

/// `path` and each directory above it: the spellings an `include`
/// entry holding `path` can have.
fn at_or_above(path: &str) -> impl Iterator<Item = &str> {
    directories_of(path).chain(std::iter::once(path))
}

/// The `include` entries, ordered so that a lookup does not walk the
/// list.  Unverified: `vstd` specifies neither `str::match_indices`
/// nor `BTreeSet::range`.
pub(crate) struct IncludeSet<'a>(BTreeSet<&'a str>);

impl<'a> IncludeSet<'a> {
    pub(crate) fn new(include: &'a [Utf8PathBuf]) -> Self {
        Self(include.iter().map(|entry| entry.as_str()).collect())
    }

    /// Whether `path` is at or below an entry, by whole components.
    fn covers(&self, path: &str) -> bool {
        at_or_above(path).any(|path| self.0.contains(path))
    }

    /// Whether an entry lies below the directory `dir`.
    fn reaches_below(&self, dir: &str) -> bool {
        let prefix = format!("{dir}/");
        self.0
            .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
            .next()
            .is_some_and(|entry| entry.starts_with(&prefix))
    }
}

/// Whether the walk keeps `rel` under `include`: the root
/// manifest, the root build script, anything at or below a listed
/// path, and a directory on the way down to one.
pub(crate) fn included(rel: &str, is_dir: bool, include: &IncludeSet) -> bool {
    rel == ROOT_MANIFEST_NAME
        || (!is_dir && BUILD_SCRIPT_NAMES.contains(&rel))
        || include.covers(rel)
        || (is_dir && include.reaches_below(rel))
}

fn walk(
    root: &Path,
    dir: &Path,
    exclude_dir: Option<&Path>,
    include: Option<&IncludeSet>,
    out: &mut Vec<PackageFile>,
) -> Result<(), PackageError> {
    let read = fs::read_dir(dir).map_err(|source| PackageError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut entries: Vec<fs::DirEntry> = Vec::new();
    for entry in read {
        let entry = entry.map_err(|source| PackageError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        entries.push(entry);
    }
    // Sort by file_name so traversal is deterministic.
    entries.sort_by_key(std::fs::DirEntry::file_name);

    for entry in entries {
        let path = entry.path();
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            // No `include` entry can name a non-UTF-8 component, so the
            // entry refuses the package only inside a listed directory.
            if include.is_none_or(|include| include.covers(&rel_str(root, dir))) {
                return Err(PackageError::NonUtf8Path { path });
            }
            continue;
        };
        let file_type = entry.file_type().map_err(|source| PackageError::Io {
            path: path.clone(),
            source,
        })?;
        let rel = rel_str(root, &path);
        if include.is_some_and(|include| !included(&rel, file_type.is_dir(), include)) {
            continue;
        }
        if file_type.is_symlink() {
            return Err(PackageError::SymlinkNotSupported(rel));
        }
        // Version-control state under any spelling, and the `.git` file
        // that marks a submodule or linked worktree.
        if cabin_fs::path::is_git_dir_name(name) {
            continue;
        }
        if file_type.is_dir() {
            if EXCLUDED_DIR_NAMES.contains(&name) {
                continue;
            }
            if matches!(exclude_dir, Some(excluded) if path == excluded) {
                continue;
            }
            reject_non_portable(&rel, name)?;
            walk(root, &path, exclude_dir, include, out)?;
        } else if file_type.is_file() {
            if EXCLUDED_FILE_NAMES.contains(&name)
                || name.eq_ignore_ascii_case(CREDENTIALS_FILE_NAME)
            {
                continue;
            }
            reject_non_portable(&rel, name)?;
            out.push(PackageFile {
                rel_path: rel,
                abs_path: path,
            });
        } else {
            return Err(PackageError::UnsupportedFileType(rel));
        }
    }
    Ok(())
}

/// Return `path` relative to `root`, with forward slashes. `path`
/// is assumed to have been produced by walking from `root`, so it
/// always starts with `root` as a prefix.
///
/// Every component below `root` has passed the UTF-8 gate in
/// [`walk`] (a non-UTF-8 entry name is rejected with
/// [`PackageError::NonUtf8Path`] or skipped before it reaches here),
/// so `to_str()` always yields `Some`.
pub(super) fn rel_str(root: &Path, path: &Path) -> String {
    let stripped = path.strip_prefix(root).unwrap_or(path);
    stripped
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Fail packaging when `name`, the last component of `rel`, would name a
/// different file on another platform (a Win32-reserved device name,
/// a trailing dot or space, a forbidden character).  Run for every
/// collected file and directory so authors hit the named rule locally
/// instead of an asynchronous registry rejection.
fn reject_non_portable(rel: &str, name: &str) -> Result<(), PackageError> {
    if let Some(violation) = cabin_fs::path::component_portability(name) {
        return Err(PackageError::NonPortablePath {
            path: rel.to_owned(),
            detail: violation.detail(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use std::assert_matches;

    #[test]
    fn source_entry_resolves_a_source_to_its_entry() {
        for (source, expected) in [
            ("src/main.cc", Some("src/main.cc")),
            ("./src/main.cc", Some("src/main.cc")),
            ("src/./main.cc", Some("src/main.cc")),
            ("src/../main.cc", Some("main.cc")),
            ("a/b/../c.c", Some("a/c.c")),
            ("main.c", Some("main.c")),
            ("../escape.cc", None),
            (".", None),
        ] {
            assert_eq!(
                source_entry(Utf8Path::new(source)).as_deref(),
                expected,
                "source: {source}"
            );
        }
    }

    fn paths(files: &[PackageFile]) -> Vec<&str> {
        files.iter().map(|f| f.rel_path.as_str()).collect()
    }

    #[test]
    fn collects_simple_tree() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").write_str("x").unwrap();
        dir.child("src/main.cc").write_str("y").unwrap();
        dir.child("include/example.h").write_str("z").unwrap();
        let files = collect_package_files(dir.path(), None, &[]).unwrap();
        assert_eq!(
            paths(&files),
            vec!["cabin.toml", "include/example.h", "src/main.cc"]
        );
    }

    /// `include` keeps the root manifest and the files at or below
    /// each listed path, matching whole components, and never descends
    /// elsewhere - so an unlisted symlink cannot refuse the package.
    #[test]
    fn include_keeps_only_listed_paths() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").write_str("x").unwrap();
        dir.child("include/a.h").write_str("a").unwrap();
        dir.child("include/sub/b.h").write_str("b").unwrap();
        dir.child("includes/c.h").write_str("c").unwrap();
        dir.child("src/x.cc").write_str("x").unwrap();
        dir.child("src/y.cc").write_str("y").unwrap();
        dir.child("doc/manual.html").write_str("d").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("manual.html", dir.child("doc/link").path()).unwrap();
        let include = [Utf8PathBuf::from("include"), Utf8PathBuf::from("src/x.cc")];
        let files = collect_package_files(dir.path(), None, &include).unwrap();
        assert_eq!(
            paths(&files),
            vec!["cabin.toml", "include/a.h", "include/sub/b.h", "src/x.cc"]
        );
    }

    /// The list of a recipe is what `[package.upstream]` names, and an
    /// empty one names nothing.
    #[test]
    fn a_recipe_without_patches_leaves_the_other_files_out() {
        let dir = TempDir::new().unwrap();
        for file in ["cabin.toml", "build.c", "config.h", "src/main.c"] {
            dir.child(file).touch().unwrap();
        }
        let files = collect_recipe_files(dir.path(), &[]).unwrap();
        assert_eq!(paths(&files), ["build.c", "cabin.toml"]);
    }

    /// The root build script is archived whatever `include` lists, and
    /// only there is `build.c` a build script; a package has one.
    #[test]
    fn the_root_build_script_is_always_archived() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").write_str("x").unwrap();
        dir.child("build.cpp").write_str("b").unwrap();
        dir.child("src/build.c").write_str("s").unwrap();
        dir.child("tools/build.c").write_str("t").unwrap();
        let files = collect_package_files(dir.path(), None, &[Utf8PathBuf::from("src")]).unwrap();
        assert_eq!(
            paths(&files),
            vec!["build.cpp", "cabin.toml", "src/build.c"]
        );
        let script =
            |files: &[PackageFile]| build_script(files.iter().map(|f| f.rel_path.as_str()));
        assert_eq!(script(&files).unwrap(), Some("build.cpp"));
        assert_eq!(script(&files[1..]).unwrap(), None);

        dir.child("build.c").write_str("b").unwrap();
        let files = collect_package_files(dir.path(), None, &[Utf8PathBuf::from("src")]).unwrap();
        assert_matches!(script(&files), Err(PackageError::TwoBuildScripts));

        // A directory of the name is an unlisted directory like any
        // other: the walk does not enter it.
        let include = [Utf8PathBuf::from("src")];
        assert!(!included("build.c", true, &IncludeSet::new(&include)));
    }

    /// A non-UTF-8 name outside every listed path is skipped like any
    /// other unlisted entry, while one inside a listed directory still
    /// refuses the package.  Linux only: APFS refuses such names.
    #[cfg(target_os = "linux")]
    #[test]
    fn include_skips_unlisted_non_utf8_names() {
        use std::os::unix::ffi::OsStrExt;
        let bad = std::ffi::OsStr::from_bytes(b"bad\xff");
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").write_str("x").unwrap();
        dir.child("include/a.h").write_str("a").unwrap();
        fs::write(dir.path().join(bad), "z").unwrap();
        let include = [Utf8PathBuf::from("include")];
        let files = collect_package_files(dir.path(), None, &include).unwrap();
        assert_eq!(paths(&files), vec!["cabin.toml", "include/a.h"]);
        fs::write(dir.path().join("include").join(bad), "z").unwrap();
        let err = collect_package_files(dir.path(), None, &include).unwrap_err();
        assert_matches!(err, PackageError::NonUtf8Path { .. });
    }

    /// An entry no file matches - here a case variant, which a
    /// case-insensitive host would still resolve - fails instead of
    /// shipping a package without its headers.
    #[test]
    fn include_entry_matching_nothing_is_refused() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").write_str("x").unwrap();
        dir.child("include/a.h").write_str("a").unwrap();
        let include = [Utf8PathBuf::from("Include")];
        let files = collect_package_files(dir.path(), None, &include).unwrap();
        let err = ensure_include_matched(&files, &include).unwrap_err();
        assert_matches!(&err, PackageError::IncludeMatchedNothing(entry) if entry == "Include");
    }

    /// Names that sort on both sides of `src/`, a repeated entry, and
    /// the order in which an unmatched entry is reported.
    #[test]
    fn include_lookups_match_whole_components_in_list_order() {
        let entries = ["src-gen", "src/a/b", "src0", "x/y", "src/a/b"].map(Utf8PathBuf::from);
        let include = IncludeSet::new(&entries);
        for dir in ["src", "src/a", "src/a/b", "src/a/b/c", "x"] {
            assert!(included(dir, true, &include), "{dir}");
        }
        for dir in ["sr", "src/a/b0", "src1", "x/y0"] {
            assert!(!included(dir, true, &include), "{dir}");
        }
        assert!(included("x/y/z", false, &include));
        assert!(!included("src", false, &include));

        let files = ["src/a/b/c.h", "src0"].map(|rel| PackageFile {
            rel_path: rel.to_owned(),
            abs_path: rel.into(),
        });
        let err = ensure_include_matched(&files, &entries).unwrap_err();
        assert_matches!(&err, PackageError::IncludeMatchedNothing(entry) if entry == "src-gen");
    }

    #[test]
    fn excludes_supplied_output_dir() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").write_str("x").unwrap();
        dir.child("src/main.cc").write_str("y").unwrap();
        dir.child("myoutput/stale.tar.gz")
            .write_str("old archive")
            .unwrap();
        dir.child("myoutput/stale.json")
            .write_str("old metadata")
            .unwrap();
        let files =
            collect_package_files(dir.path(), Some(&dir.path().join("myoutput")), &[]).unwrap();
        let names = paths(&files);
        assert!(names.contains(&"cabin.toml"));
        assert!(names.contains(&"src/main.cc"));
        assert!(
            !names.iter().any(|n| n.starts_with("myoutput/")),
            "myoutput contents leaked: {names:?}"
        );
    }

    #[test]
    fn exclude_outside_tree_has_no_effect() {
        let dir = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        dir.child("cabin.toml").write_str("x").unwrap();
        dir.child("src/main.cc").write_str("y").unwrap();
        let files = collect_package_files(dir.path(), Some(elsewhere.path()), &[]).unwrap();
        assert_eq!(paths(&files), vec!["cabin.toml", "src/main.cc"]);
    }

    #[test]
    fn excludes_default_directories() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").write_str("x").unwrap();
        dir.child("src/main.cc").write_str("y").unwrap();
        dir.child(".git/config").write_str("ignore").unwrap();
        dir.child("vendored/.git").write_str("ignore").unwrap();
        dir.child("vendored/lib.c").write_str("y").unwrap();
        dir.child("build/build.ninja").write_str("ignore").unwrap();
        dir.child("dist/old.tar.gz").write_str("ignore").unwrap();
        dir.child(".cabin/cache/whatever")
            .write_str("ignore")
            .unwrap();
        dir.child("node_modules/foo/index.js")
            .write_str("ignore")
            .unwrap();
        let files = collect_package_files(dir.path(), None, &[]).unwrap();
        let names = paths(&files);
        assert!(names.contains(&"cabin.toml"));
        assert!(names.contains(&"src/main.cc"));
        for excluded in &[".git", "build", "dist", ".cabin", "node_modules"] {
            assert!(
                !names.iter().any(|n| n.contains(excluded)),
                "expected no entries from {excluded}, got {names:?}"
            );
        }
    }

    #[test]
    fn excludes_default_files() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").write_str("x").unwrap();
        dir.child("compile_commands.json")
            .write_str("ignore")
            .unwrap();
        dir.child("build.ninja").write_str("ignore").unwrap();
        dir.child("cabin-toolchain.json")
            .write_str("ignore")
            .unwrap();
        dir.child("cabin.lock").write_str("ignore").unwrap();
        dir.child("credentials.toml")
            .write_str("token = \"cabin_secret\"")
            .unwrap();
        dir.child("secrets").create_dir_all().unwrap();
        dir.child("secrets/CREDENTIALS.TOML")
            .write_str("token = \"cabin_case_alias\"")
            .unwrap();
        dir.child(".DS_Store").write_str("ignore").unwrap();
        dir.child("src/main.cc").write_str("y").unwrap();
        let files = collect_package_files(dir.path(), None, &[]).unwrap();
        let names = paths(&files);
        assert!(names.contains(&"cabin.toml"));
        assert!(names.contains(&"src/main.cc"));
        for excluded in &[
            "compile_commands.json",
            "build.ninja",
            "cabin-toolchain.json",
            "cabin.lock",
            "credentials.toml",
            "secrets/CREDENTIALS.TOML",
            ".DS_Store",
        ] {
            assert!(!names.contains(excluded), "leaked: {excluded}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").write_str("x").unwrap();
        std::os::unix::fs::symlink("cabin.toml", dir.path().join("link")).unwrap();
        let err = collect_package_files(dir.path(), None, &[]).unwrap_err();
        match err {
            PackageError::SymlinkNotSupported(p) => assert_eq!(p, "link"),
            other => panic!("expected SymlinkNotSupported, got {other:?}"),
        }
    }

    /// Reading a FIFO would wait for its writer.
    #[cfg(unix)]
    #[test]
    fn rejects_what_is_neither_a_file_nor_a_directory() {
        use assert_cmd::prelude::OutputAssertExt as _;
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").touch().unwrap();
        let mut mkfifo = std::process::Command::new("mkfifo");
        cabin_env::without_registry_credentials(mkfifo.arg(dir.path().join("fifo")))
            .assert()
            .success();
        let err = collect_package_files(dir.path(), None, &[]).unwrap_err();
        assert_matches!(&err, PackageError::UnsupportedFileType(path) if path == "fifo", "{err}");
    }

    #[test]
    fn a_tree_that_holds_a_name_in_two_cases_is_refused() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").touch().unwrap();
        dir.child("README").touch().unwrap();
        if dir.child("readme").exists() {
            return; // This directory holds one of the two.
        }
        dir.child("readme").touch().unwrap();
        let err = collect_package_files(dir.path(), None, &[]).unwrap_err();
        assert_matches!(
            &err,
            PackageError::CaseConflictingPaths { first, second }
                if matches!((&**first, &**second), ("README", "readme") | ("readme", "README")),
            "{err}"
        );
    }

    #[test]
    fn rejects_case_folded_name_collision() {
        // `README` and `readme` coexist on a case-sensitive host but
        // alias on macOS / Windows; the verifier rejects the pair, so
        // packaging must fail locally instead.
        let files = [
            PackageFile {
                rel_path: "README".to_owned(),
                abs_path: PathBuf::from("/x/README"),
            },
            PackageFile {
                rel_path: "readme".to_owned(),
                abs_path: PathBuf::from("/x/readme"),
            },
        ];
        let err = reject_case_conflicts(&files).unwrap_err();
        assert_matches!(err, PackageError::CaseConflictingPaths { .. });
    }

    #[test]
    fn rejects_normalization_aliased_name_collision() {
        // macOS filesystems resolve composed and decomposed spellings
        // to one file.
        let files = [
            PackageFile {
                rel_path: "\u{c5}.h".to_owned(),
                abs_path: PathBuf::from("/x/composed.h"),
            },
            PackageFile {
                rel_path: "A\u{30a}.h".to_owned(),
                abs_path: PathBuf::from("/x/decomposed.h"),
            },
        ];
        let err = reject_case_conflicts(&files).unwrap_err();
        assert_matches!(err, PackageError::CaseConflictingPaths { .. });
    }

    #[test]
    fn rejects_case_folded_file_and_directory() {
        // A file `A` and a directory component `a/` fold together, the
        // `case_conflict` the verifier flags as a file-used-as-parent.
        let files = [
            PackageFile {
                rel_path: "A".to_owned(),
                abs_path: PathBuf::from("/x/A"),
            },
            PackageFile {
                rel_path: "a/b".to_owned(),
                abs_path: PathBuf::from("/x/a/b"),
            },
        ];
        let err = reject_case_conflicts(&files).unwrap_err();
        assert_matches!(err, PackageError::CaseConflictingPaths { .. });
    }

    #[test]
    fn nested_directories_of_the_same_case_do_not_conflict() {
        let files = [
            PackageFile {
                rel_path: "src/a.c".to_owned(),
                abs_path: PathBuf::from("/x/src/a.c"),
            },
            PackageFile {
                rel_path: "src/b.c".to_owned(),
                abs_path: PathBuf::from("/x/src/b.c"),
            },
        ];
        reject_case_conflicts(&files).unwrap();
    }

    #[test]
    fn ensure_manifest_included_rejects_archive_without_root_manifest() {
        let files = vec![PackageFile {
            rel_path: "src/main.cc".to_owned(),
            abs_path: PathBuf::from("/abs/src/main.cc"),
        }];
        let err = ensure_manifest_included(&files).unwrap_err();
        assert_matches!(err, PackageError::ArchiveMissingManifest);
    }

    #[test]
    fn deterministic_archive_for_same_input() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").write_str("x").unwrap();
        dir.child("src/main.cc").write_str("y").unwrap();
        let files = collect_package_files(dir.path(), None, &[]).unwrap();
        let bytes_a = build_zip(&files, None).unwrap();
        let bytes_b = build_zip(&files, None).unwrap();
        assert_eq!(bytes_a, bytes_b, "archives must be byte-identical");
    }

    #[test]
    fn build_zip_refuses_one_file_or_one_path_byte_past_the_limits() {
        let dir = TempDir::new().unwrap();
        dir.child("f").write_str("x").unwrap();
        let file = |rel_path: String| PackageFile {
            rel_path,
            abs_path: dir.path().join("f"),
        };
        let longest = "p".repeat(MAX_PATH_BYTES);
        let mut files: Vec<PackageFile> =
            (1..MAX_ENTRIES).map(|i| file(format!("{i:05}"))).collect();
        files.push(file(longest.clone()));
        build_zip(&files, None).unwrap();

        files.push(file("q".to_owned()));
        assert_matches!(
            build_zip(&files, None),
            Err(PackageError::TooManyFiles { count }) if count == MAX_ENTRIES + 1
        );
        // Directories have their own cap of the same size.  The first 79
        // files take 9954.
        let below = |i: usize, depth| file(format!("{i:02}{}/f", "/d".repeat(depth)));
        let mut deep: Vec<PackageFile> = (0..80).map(|i| below(i, 125)).collect();
        for (depth, directories) in [(125, 10_080), (46, 10_001)] {
            deep[79] = below(79, depth);
            assert_matches!(
                build_zip(&deep, None),
                Err(PackageError::TooManyDirectories { count }) if count == directories
            );
        }
        deep[79] = below(79, 45);
        deep.insert(0, file("00/a-second-file".to_owned()));
        build_zip(&deep, None).unwrap();
        assert_matches!(
            build_zip(&[file(longest + "p")], None),
            Err(PackageError::PathTooLong { path }) if path.len() == MAX_PATH_BYTES + 1
        );
    }

    #[test]
    fn an_error_of_the_zip_writer_keeps_its_message() {
        let source = zip::result::ZipError::UnsupportedArchive("an entry of an odd kind");
        let expected = source.to_string();
        assert_matches!(
            zip_write_error(source),
            PackageError::ArchiveWrite(err) if err.to_string().contains(&expected)
        );
    }

    #[test]
    fn archive_can_be_extracted_back() {
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml")
            .write_str("[package]\nname = \"x\"\n")
            .unwrap();
        dir.child("src/main.cc")
            .write_str("int main() {}\n")
            .unwrap();
        let files = collect_package_files(dir.path(), None, &[]).unwrap();
        let bytes = build_zip(&files, None).unwrap();

        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut seen: Vec<String> = (0..zip.len())
            .map(|i| zip.by_index(i).unwrap().name().unwrap().into_owned())
            .collect();
        seen.sort();
        assert_eq!(seen, vec!["cabin.toml", "src/main.cc"]);
    }

    #[test]
    fn archive_entries_have_no_extra_fields_and_deflate() {
        // Pins the strict-profile risk that the zip writer emits an
        // extra field (zip64, timestamp, unix-extra): every entry
        // must carry none, deflate, and the 1980-01-01 timestamp.
        let dir = TempDir::new().unwrap();
        dir.child("cabin.toml").write_str("x").unwrap();
        dir.child("src/main.cc").write_str("y").unwrap();
        let files = collect_package_files(dir.path(), None, &[]).unwrap();
        let bytes = build_zip(&files, None).unwrap();

        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        assert!(zip.len() >= 2);
        for i in 0..zip.len() {
            let entry = zip.by_index(i).unwrap();
            assert!(
                entry.extra_data().unwrap_or_default().is_empty(),
                "entry `{}` carries extra-field bytes",
                entry.name().unwrap()
            );
            assert_eq!(entry.compression(), CompressionMethod::Deflated);
            assert_eq!(entry.last_modified(), Some(DateTime::default()));
        }
    }

    /// Unix-only because the fixtures create real files with names
    /// Windows would refuse; the exhaustive per-string matrix lives in
    /// `cabin-fs`.
    #[cfg(unix)]
    #[test]
    fn collect_rejects_non_portable_path_components() {
        for (name, detail) in [
            ("a:b.h", "colon"),
            ("CON", "windows device name"),
            ("file.", "trailing dot"),
            ("file ", "trailing space"),
            ("ctrl\tname", "control character"),
        ] {
            let dir = TempDir::new().unwrap();
            dir.child("cabin.toml").write_str("x").unwrap();
            fs::write(dir.path().join(name), b"x").unwrap();
            let err = collect_package_files(dir.path(), None, &[]).unwrap_err();
            match err {
                PackageError::NonPortablePath { path, detail: got } => {
                    assert!(path.contains(name), "unexpected path `{path}` for {name:?}");
                    assert_eq!(got, detail, "wrong rule for {name:?}");
                }
                other => panic!("expected NonPortablePath for {name:?}, got {other:?}"),
            }
        }
    }
}
