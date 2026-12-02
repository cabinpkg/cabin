//! The files `cabin install --lib` copies for a library target.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use camino::{Utf8Path, Utf8PathBuf};

/// The files an installation of libraries takes, each with its path
/// in the root: every one of `libraries` under `lib/`, and under
/// `include/` every header of `include_dirs`, at the path a compile
/// names it by.
///
/// A header is a file below an include directory with one of
/// [`HEADER_EXTENSIONS`], or with no extension unless it is beside a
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
pub(crate) fn files(
    libraries: &[Utf8PathBuf],
    include_dirs: &[Utf8PathBuf],
) -> Result<Vec<(String, PathBuf)>> {
    let mut files = BTreeMap::new();
    for library in libraries {
        let name = library.file_name().expect("a library has a file name");
        place(&mut files, format!("lib/{name}"), library.as_std_path())?;
    }
    for dir in include_dirs {
        let dir = dir.as_std_path();
        // shortcut: a link in the path above the include directory is
        // followed, as far up as the package's root is not known here;
        // pass each directory with its package's root to refuse that too.
        if dir.symlink_metadata().is_ok_and(|at| at.is_symlink()) {
            return Err(link(dir));
        }
        headers(&mut files, dir, "include")?;
    }
    Ok(files.into_iter().collect())
}

/// The extensions of the files C and C++ sources include, those of
/// the parts a header is split into (`.inl`, `.ipp`, `.tcc`, `.tpp`)
/// and of the tables it includes (`.inc`, `.def`) among them.
const HEADER_EXTENSIONS: [&str; 12] = [
    "h", "hh", "hpp", "hxx", "h++", "H", "inc", "inl", "ipp", "tcc", "tpp", "def",
];

fn link(path: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "{} is a link, which `cabin install --lib` does not follow; put what it leads to in its place",
        path.display()
    )
}

fn headers(files: &mut BTreeMap<String, PathBuf>, dir: &Path, at: &str) -> Result<()> {
    let package_root = dir.join("cabin.toml").exists();
    let read = || -> std::io::Result<Vec<fs::DirEntry>> { fs::read_dir(dir)?.collect() };
    let mut entries = read().with_context(|| format!("failed to read {}", dir.display()))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            bail!("{} is not named in UTF-8", path.display());
        };
        let to = format!("{at}/{name}");
        let kind = entry
            .file_type()
            .with_context(|| format!("failed to read {}", path.display()))?;
        let header = is_header(Utf8Path::new(&name), package_root);
        if kind.is_symlink() && (path.is_dir() || header) {
            return Err(link(&path));
        }
        if kind.is_dir() {
            if !path.join(cabin_build::owner::OWNER_FILENAME).exists() {
                headers(files, &path, &to)?;
            }
        } else if kind.is_file() && header {
            place(files, to, &path)?;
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

fn place(files: &mut BTreeMap<String, PathBuf>, to: String, from: &Path) -> Result<()> {
    if let Some(first) = files.get(&to) {
        let same = || -> std::io::Result<bool> { Ok(fs::read(first)? == fs::read(from)?) };
        let same = first == from
            || same().with_context(|| format!("failed to read {}", from.display()))?;
        if !same {
            bail!(
                "{} and {} would both be installed as `{to}`",
                first.display(),
                from.display()
            );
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

    fn placed(files: &[(String, PathBuf)]) -> Vec<&str> {
        files.iter().map(|(to, _)| to.as_str()).collect()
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
        let err = files(&[], &dirs(&["a", "c"])).unwrap_err();
        assert!(err.to_string().contains("`include/config.h`"), "{err}");
    }
}
