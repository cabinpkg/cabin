//! The files an installation copies for a library target.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use camino::{Utf8Path, Utf8PathBuf};

use crate::{Error, io_at};

/// One source per destination, plus all the public header paths.
/// A module scan can name either copy of two identical headers.
#[derive(Debug, Default)]
pub struct Files {
    pub paths: BTreeMap<String, PathBuf>,
    pub(crate) headers: BTreeSet<PathBuf>,
}

/// The files an installation of libraries takes, each with its path
/// in the root: every one of `libraries` under `lib/`, and under
/// `include/` every header of `include_dirs`, at the path a compile
/// names it by.
///
/// A header is a file below an include directory with one of
/// `HEADER_EXTENSIONS`, or with no extension unless it is beside a
/// `cabin.toml`: a package whose include directory is its own root
/// has a `README` and a `LICENSE` there, and its sources, build files,
/// and documentation beside and below its headers.  What a name
/// starting with `.` or a Cabin build directory holds is not looked
/// at.
///
/// # Errors
/// When two different files would be installed at one path, and when
/// an include directory is a link, or holds a link to a directory or
/// to a header, which a compile follows and this does not: a link in
/// a package's sources may lead to any file its user can read.
pub fn files(libraries: &[Utf8PathBuf], include_dirs: &[Utf8PathBuf]) -> Result<Files, Error> {
    let mut files = Files::default();
    for library in libraries {
        place(&mut files.paths, placed(library), library.as_std_path())?;
    }
    for dir in include_dirs {
        let dir = dir.as_std_path();
        // shortcut: a link in the path above the include directory is
        // followed, as far up as the package's root is not known here;
        // pass each directory with its package's root to refuse that too.
        if dir.symlink_metadata().is_ok_and(|at| at.is_symlink()) {
            return Err(Error::Link(dir.to_owned()));
        }
        headers(&mut files, dir, "include")?;
    }
    Ok(files)
}

/// Where in the root the library file `file` goes: a DLL beside the
/// programs, where Windows looks for what they load, and every other
/// file a link names or a program loads in `lib`.
#[must_use]
pub fn placed(file: &Utf8Path) -> String {
    let name = file.file_name().unwrap_or(file.as_str());
    let dll = file
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("dll"));
    format!("{}/{name}", if dll { "bin" } else { "lib" })
}

/// The extensions of the files C and C++ sources include, those of
/// the parts a header is split into (`.inl`, `.ipp`, `.tcc`, `.tpp`)
/// and of the tables it includes (`.inc`, `.def`) among them.
const HEADER_EXTENSIONS: [&str; 12] = [
    "h", "hh", "hpp", "hxx", "h++", "H", "inc", "inl", "ipp", "tcc", "tpp", "def",
];

fn headers(files: &mut Files, dir: &Path, at: &str) -> Result<(), Error> {
    let package_root = dir.join("cabin.toml").exists();
    let read = || -> std::io::Result<Vec<fs::DirEntry>> { fs::read_dir(dir)?.collect() };
    let mut entries = io_at(dir, read())?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(Error::NotUtf8(path));
        };
        let to = format!("{at}/{name}");
        let kind = io_at(&path, entry.file_type())?;
        let header = is_header(Utf8Path::new(&name), package_root);
        if kind.is_symlink() && (path.is_dir() || header) {
            return Err(Error::Link(path));
        }
        if kind.is_dir() {
            if !path.join(cabin_build::owner::OWNER_FILENAME).exists() {
                headers(files, &path, &to)?;
            }
        } else if kind.is_file() && header {
            place(&mut files.paths, to, &path)?;
            files.headers.insert(path);
        }
    }
    Ok(())
}

fn is_header(name: &Utf8Path, in_package_root: bool) -> bool {
    match name.extension() {
        Some(extension) => HEADER_EXTENSIONS.contains(&extension),
        // `Eigen/Core` is a header.
        None => !in_package_root,
    }
}

pub(crate) fn place(
    files: &mut BTreeMap<String, PathBuf>,
    to: String,
    from: &Path,
) -> Result<(), Error> {
    if let Some(first) = files.get(&to) {
        let same = || -> std::io::Result<bool> { Ok(fs::read(first)? == fs::read(from)?) };
        if first != from && !io_at(from, same())? {
            return Err(Error::SamePath {
                first: first.clone(),
                second: from.to_owned(),
                to,
            });
        }
        return Ok(());
    }
    files.insert(to, from.to_owned());
    Ok(())
}

#[cfg(test)]
mod tests {
    use assert_fs::TempDir;
    use assert_fs::prelude::*;

    use super::*;

    fn utf8(dir: &TempDir, path: &str) -> Utf8PathBuf {
        Utf8PathBuf::from_path_buf(dir.path().join(path)).unwrap()
    }

    fn placed(files: &Files) -> Vec<&str> {
        files.paths.keys().map(String::as_str).collect()
    }

    /// A package whose include directory is its root installs its
    /// headers, and not what else is there.
    #[test]
    fn headers_are_the_files_of_an_include_directory_that_sources_include() {
        let dir = TempDir::new().unwrap();
        for file in [
            "pkg/cabin.toml",
            "pkg/cabin.lock",
            "pkg/README",
            "pkg/README.md",
            "pkg/greet.h",
            "pkg/greet.c",
            "pkg/greet/detail.hpp",
            "pkg/greet/impl.cc",
            "pkg/greet/tables.inc",
            "pkg/greet/CMakeLists.txt",
            "pkg/greet/Core",
            "pkg/arch/startup.S",
            "pkg/.git/config",
            "pkg/.hidden/hidden.h",
            "pkg/build/.cabin-workspace",
            "pkg/build/dev/generated.h",
            "out/libgreet.a",
        ] {
            dir.child(file).write_str(file).unwrap();
        }
        let files = files(&[utf8(&dir, "out/libgreet.a")], &[utf8(&dir, "pkg")]).unwrap();
        assert_eq!(
            placed(&files),
            [
                "include/greet.h",
                "include/greet/Core",
                "include/greet/detail.hpp",
                "include/greet/tables.inc",
                "lib/libgreet.a",
            ]
        );
    }

    /// A compile reads headers through a link, so leaving them out
    /// would install a library that does not compile, and copying one
    /// would install a file from outside the package.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_directory_or_a_header_is_refused() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        dir.child("headers/api.h").write_str("api").unwrap();
        dir.child("outside").write_str("not the package's").unwrap();
        for (leads_to, link) in [("headers", "api"), ("outside", "api.h")] {
            let include = dir.child(link);
            include.child("greet.h").write_str("greet").unwrap();
            symlink(dir.path().join(leads_to), include.path().join(link)).unwrap();
            let err = files(&[], &[utf8(&dir, link)]).unwrap_err();
            assert!(err.to_string().contains("is a link"), "{err}");
        }
        // Nor may the include directory itself be one.
        let err = files(&[], &[utf8(&dir, "api/api")]).unwrap_err();
        assert!(err.to_string().contains("api is a link"), "{err}");

        // What is not installed may be a link.
        let include = dir.child("root");
        include.child("cabin.toml").write_str("").unwrap();
        include.child("greet.h").write_str("greet").unwrap();
        symlink(dir.path().join("outside"), include.path().join("LICENSE")).unwrap();
        let files = files(&[], &[utf8(&dir, "root")]).unwrap();
        assert_eq!(placed(&files), ["include/greet.h"]);
    }

    /// Two include directories merge into one, which holds one file
    /// under each name.
    #[test]
    fn two_different_files_at_one_path_are_refused() {
        let dir = TempDir::new().unwrap();
        dir.child("a/config.h").write_str("same").unwrap();
        dir.child("b/config.h").write_str("same").unwrap();
        dir.child("c/config.h").write_str("different").unwrap();
        let dirs = |names: &[&str]| -> Vec<_> { names.iter().map(|d| utf8(&dir, d)).collect() };

        let merged = files(&[], &dirs(&["a", "b"])).unwrap();
        assert_eq!(placed(&merged), ["include/config.h"]);
        assert!(merged.headers.contains(&dir.path().join("a/config.h")));
        assert!(merged.headers.contains(&dir.path().join("b/config.h")));
        let err = files(&[], &dirs(&["a", "c"])).unwrap_err();
        assert!(err.to_string().contains("`include/config.h`"), "{err}");
    }
}
