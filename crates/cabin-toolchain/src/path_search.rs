//! Shared `$PATH` executable lookup, and the program-name rules more
//! than one module reads.
//!
//! Compiler/archiver resolution ([`crate::resolve`]), compiler-wrapper
//! resolution ([`crate::wrapper`]), and Ninja discovery ([`crate::ninja`])
//! need the same "walk `$PATH`, probe each candidate, then retry with the
//! platform `EXE_SUFFIX`" search.  Keeping it in one place ensures they
//! agree on which binary on `PATH` is selected - a security-relevant
//! decision - and on the Windows `.exe`-suffix fallback.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Walk the `PATH` entries returned by `env`, returning the first
/// `name` candidate that `probe` accepts (trying the bare name first,
/// then the platform `EXE_SUFFIX`).  Empty `PATH` entries are skipped.
pub(crate) fn search_path<F, P>(name: impl AsRef<OsStr>, env: &F, probe: &P) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<OsString> + ?Sized,
    P: Fn(&Path) -> bool + ?Sized,
{
    let path_var = env("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if dir.is_empty() {
            continue;
        }
        let candidate = dir.join(name.as_ref());
        if probe(&candidate) {
            return Some(candidate);
        }
        if let Some(found) = find_with_exe_suffix(&candidate, probe) {
            return Some(found);
        }
    }
    None
}

/// Retry `path` with the platform's `EXE_SUFFIX` appended (e.g.
/// `cc` → `cc.exe` on Windows).  Returns `None` on platforms with an
/// empty suffix or when the suffixed path is not accepted by `probe`.
pub(crate) fn find_with_exe_suffix<P>(path: &Path, probe: &P) -> Option<PathBuf>
where
    P: Fn(&Path) -> bool + ?Sized,
{
    let suffix = std::env::consts::EXE_SUFFIX;
    if suffix.is_empty() {
        return None;
    }
    let mut name: OsString = path.file_name()?.to_owned();
    name.push(suffix);
    let with_suffix = path.with_file_name(name);
    if probe(&with_suffix) {
        Some(with_suffix)
    } else {
        None
    }
}

/// `file` without a lowercase `.exe`, and the `.exe` taken off, empty if
/// none.
pub(crate) fn split_exe(file: &str) -> (&str, &str) {
    file.strip_suffix(".exe")
        .map_or((file, ""), |stem| (stem, ".exe"))
}

/// What follows `clang-cl` in the name, without `.exe`, of LLVM's
/// `cl.exe`-compatible driver: nothing, or a suffix such as `-18`.  `None`
/// for any other program.
pub(crate) fn clang_cl_suffix(stem: &str) -> Option<&str> {
    stem.strip_prefix("clang-cl")
        .filter(|rest| rest.is_empty() || rest.starts_with('-'))
}

/// Whether resolution looks `spec` up on `PATH`, which the user
/// controls, rather than reading it as a path a project could point
/// into its own checkout.  It is a single plain component with no
/// separator of either kind: resolution reads any separator as a path,
/// and Windows reads `C:x` as a drive-relative one.
pub fn is_path_lookup_name(spec: &str) -> bool {
    let mut components = Path::new(spec).components();
    !spec.contains(['/', '\\'])
        && matches!(
            (components.next(), components.next()),
            (Some(std::path::Component::Normal(_)), None)
        )
}

/// Whether `name` lexically looks like a path rather than a bare
/// program name to look up on `PATH` - it contains a `/` separator
/// (or a `\` on Windows).  This is the rule `ToolSpec::parse` uses for
/// `CC` / `CXX` / `AR`, applied to `NINJA`, whose value may not be UTF-8.
pub(crate) fn looks_like_relative_path(name: &str) -> bool {
    name.contains('/') || (cfg!(windows) && name.contains('\\'))
}

#[cfg(test)]
mod tests {
    use super::is_path_lookup_name;

    #[test]
    fn only_a_single_plain_component_is_looked_up_on_path() {
        assert!(is_path_lookup_name("clang++"));
        for spec in [".", "..", "./cc", "shim/.", "bin\\cc", "/usr/bin/cc"] {
            assert!(!is_path_lookup_name(spec), "{spec}");
        }
        #[cfg(windows)]
        assert!(!is_path_lookup_name("C:cc"));
    }
}
