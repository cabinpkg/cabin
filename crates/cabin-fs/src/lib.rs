//! Small filesystem helpers shared by Cabin production crates.
//!
//! It owns the atomic-write boilerplate, the lock-file opener, the
//! lexical path-safety predicates, and the canonicalization and `..`
//! resolution that multiple production crates would otherwise duplicate.
//! Callers keep responsibility for parent-directory creation, for
//! archive- or context-specific extraction policy, and for mapping the
//! returned [`std::io::Error`] onto their own domain error types so the
//! destination path stays visible in diagnostics.

pub mod path;

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};

/// Atomically replace `path` with `contents`.
///
/// The new bytes are staged in a sibling temporary file and only
/// renamed onto `path` after a successful write, so an interrupted
/// run leaves any previous contents of `path` intact.  The parent
/// directory must already exist; this helper does not create it.
///
/// The replacement may swap a symlink at `path` for a regular file
/// rather than writing through the symlink target, and does not
/// promise to preserve timestamps, ACLs, xattrs, or ownership.
/// These limits come from the underlying `atomic-write-file` crate.
///
/// On Unix, a regular file at `path` passes its mode on to its
/// replacement.  Anything else there does not, so a file that replaces
/// a symlink gets the mode of a new file: `0o666` less the umask.
///
/// # Errors
/// Returns the [`std::io::Error`] from opening the staging temporary
/// file (for example when `path`'s parent directory does not exist),
/// from writing `contents`, or from the final commit/rename onto
/// `path`.
pub fn write_atomic(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let path = path.as_ref();
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut options = atomic_write_file::OpenOptions::new();
    // Only a regular file's mode and owner are carried over; the crate
    // would take them from whatever entry is at `path`.
    #[cfg(unix)]
    if std::fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_file()) {
        use atomic_write_file::unix::OpenOptionsExt as _;
        options.preserve_mode(false).preserve_owner(false);
    }
    let mut file = options.open(path)?;
    file.write_all(contents.as_ref())?;
    file.commit()?;
    Ok(())
}

/// `path` with each `..` removed along with the component before it,
/// without looking at the file system.  Where that component is a
/// symlink the result names another file than `path` does, so use and
/// check the result, not `path`.
///
/// Outside Verus: it has no specification for [`Path::components`].
#[must_use]
pub fn without_dot_dots(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                plain.pop();
            }
            other => plain.push(other),
        }
    }
    plain
}

/// The first symlink (on Windows, a junction too) among the existing
/// components of `path` below `root`, so a caller can refuse to create,
/// read, or write through one.  `root` itself is not examined, and the
/// walk ends at the first component that does not exist, so `path` must
/// not hold `..`.
///
/// Outside Verus: the answer is what `symlink_metadata` says, which has
/// no specification.
///
/// # Errors
/// [`io::ErrorKind::InvalidInput`] when `path` does not start with
/// `root`, and any other error reading a component.
pub fn first_symlink_below(root: &Path, path: &Path) -> io::Result<Option<PathBuf>> {
    let relative = path
        .strip_prefix(root)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => return Ok(Some(current)),
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(err),
        }
    }
    Ok(None)
}

/// Resolve `path` to Cabin's canonical spelling: the real,
/// symlink-resolved absolute path, without the Windows `\\?\` verbatim
/// prefix that [`std::fs::canonicalize`] prepends wherever the path can
/// be spelled without it.
///
/// Workspace member resolution, source discovery exclusions, and
/// build-dir/source overlap checks route through here so one file has
/// one canonical form across crates and a comparison never spuriously
/// fails on a spelling difference.
///
/// On non-Windows this is exactly [`std::fs::canonicalize`].  On Windows
/// it additionally collapses 8.3 short names (`RUNNER~1` ->
/// `runneradmin`) and strips the verbatim prefix, which MSVC's
/// front-end cannot open and which breaks naive [`PathBuf`] equality
/// against the non-verbatim paths the rest of the toolchain produces.
///
/// # Errors
/// Propagates the [`std::io::Error`] from the underlying
/// canonicalization (most commonly when `path` does not exist).
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    dunce::canonicalize(path)
}

/// Like [`canonicalize`], but fall back to `path` unchanged when it
/// cannot be resolved (for example, an exclusion entry that names a
/// file that does not exist).
///
/// Use this for best-effort comparisons where an unresolvable path
/// should still be usable as-is rather than aborting the operation.
pub fn canonicalize_or_input(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Spell the absolute `path` without the `..` components the OS would
/// resolve through the filesystem, so a tool that drops `..` lexically
/// (Ninja) names the same directory as the OS.  Nothing is created.
///
/// On Unix, `link/../x` is the parent of the symlink's target, not the
/// directory holding `link`.  Each component up to the last `..`
/// resolves through the filesystem while it exists; a name that does
/// not exist yet stays as spelled, and a `..` after it removes it, as
/// the OS will once it is created.  Windows resolves `..` lexically, so
/// there `path` comes back as is.
///
/// # Errors
/// A `..` after a file or a dangling symlink, which the OS refuses, or
/// any other error reading a component.
pub fn resolve_dot_dots(path: &Path) -> io::Result<PathBuf> {
    let components: Vec<_> = path.components().collect();
    let Some(last) = components
        .iter()
        .rposition(|component| *component == Component::ParentDir)
        .filter(|_| cfg!(unix))
    else {
        return Ok(path.to_path_buf());
    };
    let mut resolved = PathBuf::new();
    let mut missing = Vec::new();
    for component in &components[..=last] {
        match component {
            Component::ParentDir if missing.pop().is_some() => {}
            Component::Normal(_) if !missing.is_empty() => missing.push(component.as_os_str()),
            Component::ParentDir | Component::Normal(_) => {
                // macOS `realpath` accepts `file/..`; `stat` refuses it.
                let step = resolved.join(component);
                match std::fs::metadata(&step).and_then(|_| canonicalize(&step)) {
                    Ok(path) => resolved = path,
                    // A dangling symlink is a name the OS cannot pass through.
                    Err(err)
                        if err.kind() == io::ErrorKind::NotFound
                            && std::fs::symlink_metadata(&step).is_err() =>
                    {
                        missing.push(component.as_os_str());
                    }
                    Err(err) => return Err(err),
                }
            }
            other => resolved.push(other),
        }
    }
    resolved.extend(missing);
    resolved.extend(&components[last + 1..]);
    Ok(resolved)
}

/// Whether names in `dir` match ignoring ASCII letter case, as on
/// Windows and macOS by default, without creating anything: whether an
/// entry whose name holds a letter is found under that name with each
/// letter's case swapped.  While `dir` is missing, its nearest existing
/// ancestor answers, since a directory created there inherits that
/// one's setting.  `None` when that directory holds no such entry or
/// the lookup fails.
///
/// Case sensitivity can be a directory's own setting (Linux casefold,
/// Windows per-directory) or another volume's behind a symlink, so an
/// existing directory never takes its parent's answer.  A
/// case-sensitive directory holding exactly the swapped name too reads
/// as ignoring case.
pub fn ignores_case(dir: &Path) -> Option<bool> {
    let dir = dir.ancestors().find(|dir| dir.exists())?;
    let name = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .find(|name| name.bytes().any(|byte| byte.is_ascii_alphabetic()))?;
    let swapped: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    match std::fs::symlink_metadata(dir.join(swapped)) {
        Ok(_) => Some(true),
        // A miss means case matters only while the entry still exists.
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            std::fs::symlink_metadata(dir.join(&name))
                .is_ok()
                .then_some(false)
        }
        Err(_) => None,
    }
}

/// Whether a file-lock error means the file system has no file locks.
/// std maps `ENOSYS` and `EOPNOTSUPP` to [`io::ErrorKind::Unsupported`],
/// but not `ENOTSUP`, a distinct errno on macOS, whose `flock` returns
/// it for a file system without advisory locks, nor Windows'
/// `ERROR_INVALID_FUNCTION`, which a network share's `LockFileEx` can.
#[must_use]
pub fn locking_unsupported(err: &io::Error) -> bool {
    #[cfg(unix)]
    let unlockable = err.raw_os_error() == Some(libc::ENOTSUP);
    // ERROR_INVALID_FUNCTION.
    #[cfg(windows)]
    let unlockable = err.raw_os_error() == Some(1);
    #[cfg(not(any(unix, windows)))]
    let unlockable = false;
    unlockable || err.kind() == io::ErrorKind::Unsupported
}

/// Open the lock file at `path` for writing, creating it when nothing
/// is there, without truncating it.  The parent directory must exist.
///
/// Only a regular file is opened: creating through a symlink would make
/// its target, and opening a FIFO blocks.  On Unix the open itself does
/// not follow a link.  Elsewhere the check and the open are not atomic.
///
/// # Errors
/// Returns an [`std::io::Error`] when something other than a regular
/// file is at `path`, or when the file cannot be opened or created.
pub fn open_lock_file(path: &Path) -> io::Result<File> {
    if std::fs::symlink_metadata(path).is_ok_and(|at| !at.is_file()) {
        return Err(io::Error::other(
            "lock path exists but is not a regular file",
        ));
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    use assert_fs::TempDir;

    fn mkdir(path: PathBuf) -> PathBuf {
        std::fs::create_dir(&path).unwrap();
        path
    }

    /// Whether creating `probe`'s case-swapped spelling in `dir` finds
    /// the file already there: how the file system really treats case.
    /// Leaves `dir` as it found it.
    fn creating_ignores_case(dir: &Path) -> bool {
        std::fs::write(dir.join("probe"), "").unwrap();
        let ignores = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join("PROBE"))
        {
            Ok(file) => {
                drop(file);
                std::fs::remove_file(dir.join("PROBE")).unwrap();
                false
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => true,
            Err(err) => panic!("{err}"),
        };
        std::fs::remove_file(dir.join("probe")).unwrap();
        ignores
    }

    #[test]
    fn open_lock_file_opens_only_a_regular_file() {
        use std::io::Write;

        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("lock");
        open_lock_file(&path).unwrap().write_all(b"owner").unwrap();
        drop(open_lock_file(&path).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"owner");

        open_lock_file(&mkdir(tmp.path().join("dir"))).unwrap_err();
    }

    #[cfg(unix)]
    #[test]
    fn open_lock_file_does_not_create_a_symlink_target() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("lock");
        let target = tmp.path().join("target");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        open_lock_file(&path).unwrap_err();
        assert!(!target.exists());
    }

    #[test]
    fn ignores_case_answers_as_creating_files_does() {
        let tmp = TempDir::new().unwrap();
        let dir = mkdir(tmp.path().join("dir"));
        let truth = creating_ignores_case(&dir);
        std::fs::write(dir.join("build.ninja"), "").unwrap();
        assert_eq!(ignores_case(&dir), Some(truth));
        // A directory not created yet takes the answer of the nearest
        // one that exists, but an existing one never does.
        assert_eq!(ignores_case(&dir.join("dev/packages")), Some(truth));
        let empty = mkdir(dir.join("empty"));
        std::fs::write(empty.join("123"), "").unwrap();
        assert_eq!(ignores_case(&empty), None);
        assert_eq!(ignores_case(&empty.join("dev")), None);
    }

    /// Windows can make one directory case-sensitive; only where that
    /// is available (it needs the Windows Subsystem for Linux feature).
    #[cfg(windows)]
    #[test]
    fn ignores_case_reads_a_windows_case_sensitive_directory() {
        let tmp = TempDir::new().unwrap();
        let dir = mkdir(tmp.path().join("sensitive"));
        let enabled = std::process::Command::new("fsutil.exe")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(&dir)
            .arg("enable")
            .output()
            .is_ok_and(|out| out.status.success());
        if !enabled {
            eprintln!("skipped: this machine cannot make a directory case-sensitive");
            return;
        }
        assert!(!creating_ignores_case(&dir));
        std::fs::write(dir.join("build.ninja"), "").unwrap();
        assert_eq!(ignores_case(&dir), Some(false));
        let parent = creating_ignores_case(tmp.path());
        assert_eq!(ignores_case(tmp.path()), Some(parent));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_dot_dots_follows_what_exists_without_creating_anything() {
        let tmp = TempDir::new().unwrap();
        let root = canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::os::unix::fs::symlink(root.join("a/b"), root.join("link")).unwrap();
        std::fs::write(root.join("file"), "").unwrap();
        std::os::unix::fs::symlink(root.join("gone"), root.join("dangling")).unwrap();
        let resolve = |spelling: &str| resolve_dot_dots(&root.join(spelling));
        assert_eq!(resolve("link/../build").unwrap(), root.join("a/build"));
        assert_eq!(
            resolve("link/new/../build").unwrap(),
            root.join("a/b/build")
        );
        assert_eq!(
            resolve("link/../new/../x/build").unwrap(),
            root.join("a/x/build")
        );
        assert_eq!(
            resolve("new/../link/../build").unwrap(),
            root.join("a/build")
        );
        assert_eq!(resolve("link/build").unwrap(), root.join("link/build"));
        assert!(resolve("file/../build").is_err());
        assert!(resolve("dangling/../build").is_err());
        assert!(!root.join("a/b/new").exists() && !root.join("a/new").exists());
    }

    #[cfg(unix)]
    #[test]
    fn first_symlink_below_finds_links_under_the_root_only() {
        let tmp = TempDir::new().unwrap();
        let real = mkdir(tmp.path().join("real"));
        let root = tmp.path().join("root");
        std::os::unix::fs::symlink(&real, &root).unwrap();
        mkdir(root.join("plain"));
        std::os::unix::fs::symlink(tmp.path().join("gone"), root.join("plain/link")).unwrap();
        let find = |path: &str| first_symlink_below(&root, &root.join(path)).unwrap();
        assert_eq!(find("plain/missing/deeper"), None);
        assert_eq!(find("plain/link/deeper"), Some(root.join("plain/link")));
        assert!(first_symlink_below(&root, &real).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_gives_a_link_replacement_a_new_files_mode() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDir::new().unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        let fresh = dir.path().join("fresh");
        std::fs::write(&fresh, b"").unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"kept").unwrap();

        for (name, destination) in [("link", &target), ("dangling", &dir.path().join("gone"))] {
            let link = dir.path().join(name);
            std::os::unix::fs::symlink(destination, &link).unwrap();
            write_atomic(&link, b"new").unwrap();
            assert!(
                std::fs::symlink_metadata(&link).unwrap().is_file(),
                "{name}"
            );
            assert_eq!(mode(&link), mode(&fresh), "{name}");
        }
        assert_eq!(std::fs::read(&target).unwrap(), b"kept");

        std::fs::set_permissions(&fresh, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_atomic(&fresh, b"new").unwrap();
        assert_eq!(mode(&fresh), 0o640);
    }

    #[test]
    fn write_atomic_creates_destination_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("out.txt");
        write_atomic(&path, b"hello").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
    }

    #[test]
    fn write_atomic_replaces_existing_destination_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("out.txt");
        std::fs::write(&path, b"stale").unwrap();
        write_atomic(&path, b"fresh").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"fresh");
    }

    #[test]
    fn write_atomic_accepts_string_contents() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("out.txt");
        write_atomic(&path, "string body").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "string body");
    }

    #[test]
    fn write_atomic_fails_when_parent_directory_missing() {
        let dir = TempDir::new().unwrap();
        let missing_parent = dir.path().join("nonexistent").join("out.txt");
        let err = write_atomic(&missing_parent, b"body").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!missing_parent.exists());
    }

    #[test]
    fn write_atomic_failure_does_not_touch_unrelated_destinations() {
        // The missing parent fails `open` before any sibling temporary
        // file is staged.
        let dir = TempDir::new().unwrap();
        let dest = dir.path().join("kept.txt");
        std::fs::write(&dest, b"original").unwrap();
        let missing_parent = dir.path().join("nonexistent").join("kept.txt");
        let _ = write_atomic(&missing_parent, b"replacement").unwrap_err();
        assert_eq!(std::fs::read(&dest).unwrap(), b"original");
    }

    #[test]
    fn canonicalize_resolves_existing_file_without_verbatim_prefix() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("file.txt");
        std::fs::write(&path, b"x").unwrap();

        let canonical = canonicalize(&path).unwrap();
        assert!(canonical.is_absolute());
        assert!(!canonical.to_string_lossy().starts_with(r"\\?\"));
        assert_eq!(std::fs::read(&canonical).unwrap(), b"x");
    }

    #[test]
    fn canonicalize_errors_on_missing_path() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("does-not-exist");
        assert!(canonicalize(&missing).is_err());
    }

    #[test]
    fn canonicalize_or_input_falls_back_to_the_given_path() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("does-not-exist");
        assert_eq!(canonicalize_or_input(&missing), missing);
    }

    #[cfg(unix)]
    #[test]
    fn enotsup_means_a_file_system_without_file_locks() {
        let err = io::Error::from_raw_os_error(libc::ENOTSUP);
        assert!(locking_unsupported(&err), "{err}");
    }

    #[cfg(windows)]
    #[test]
    fn an_invalid_function_means_a_file_system_without_file_locks() {
        let err = io::Error::from_raw_os_error(1);
        assert!(locking_unsupported(&err), "{err}");
    }

    /// Going on without a lock is only for file systems that have none.
    #[test]
    fn no_other_failure_means_a_file_system_without_file_locks() {
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::WouldBlock,
            io::ErrorKind::Interrupted,
            io::ErrorKind::NotFound,
        ] {
            assert!(!locking_unsupported(&kind.into()), "{kind}");
        }
        assert!(locking_unsupported(&io::ErrorKind::Unsupported.into()));
    }
}
