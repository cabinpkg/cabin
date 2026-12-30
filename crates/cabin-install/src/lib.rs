//! The files a user installed with `cabin install`, and the record of
//! which package owns each.
//!
//! An install root holds the installed files, executables in `bin/`,
//! and Cabin's own files in `.cabin-install/`: `installs.json`, the
//! record; `lock`, which lets one command at a time change the root;
//! and `tmp/`, the files a change is moving.
//!
//! A change copies its new files into `tmp/`, renames each file it
//! replaces or removes there as well, renames the new files into
//! place, and writes the record last.  A failure before the record is
//! written renames everything back.  Nothing is journaled: running the
//! command again completes a change that was interrupted.  Files that
//! change had already added are then in the way like any the record
//! does not name, and need `force`.
//! Nothing but the record is synced, so a power loss can undo a change
//! the record already holds.
//!
//! The root may be a link, which the user named; no link below it is
//! followed on the way to a file that is written, moved, or removed.
//! The record is read as input: every path in it must be one a package
//! may own.
//!
//! What to build is the caller's, as are the files an executable
//! comes with. [`library::files`] selects libraries and headers,
//! [`modules::collect`] resolves the public module sources, and
//! [`metadata::files`] describes the result to other build systems.

use std::collections::HashMap;
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use camino::Utf8PathBuf;
use serde::{Deserialize, Serialize};

pub mod library;
pub mod metadata;
pub mod modules;
#[cfg(test)]
mod tests;

const RECORD_VERSION: u32 = 2;

/// A package installed into a root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub source: Source,
    /// The package's enabled features.
    pub features: Vec<String>,
    pub profile: String,
    pub toolchain: Toolchain,
    /// Every other package the build used.
    pub dependencies: Vec<Dependency>,
    /// The shared libraries the package's programs were linked with and
    /// load when they run.  Cabin neither installed them nor checked
    /// that a program finds them.
    #[serde(default)]
    pub runtime_libraries: Vec<Utf8PathBuf>,
    /// The files the package owns.  A version 1 record named those in
    /// `bin/` as `binaries`.
    #[serde(alias = "binaries")]
    pub files: Vec<InstalledFile>,
}

/// Where a package's sources came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Source {
    /// A directory on this machine.
    Path(Utf8PathBuf),
    /// A registry archive.
    Registry {
        checksum: String,
        /// Whether the lockfile chose the version.
        locked: bool,
    },
    /// Not built: what the system provides.
    System,
}

/// The compiler that built a package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Toolchain {
    pub compiler: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Dependency {
    pub name: String,
    pub version: String,
    pub source: Source,
}

/// A file of the root, with the SHA-256 of what Cabin put there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct InstalledFile {
    /// Relative to the root, with `/` between its components:
    /// `bin/tool`.  A version 1 record held the `name` in `bin/`.
    #[serde(alias = "name")]
    pub path: String,
    pub sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    packages: Vec<Package>,
}

/// What [`Root::install`] did to the root, by [`InstalledFile::path`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Installed {
    pub added: Vec<String>,
    pub replaced: Vec<String>,
    /// Files of the package's earlier installation that the new one
    /// does not have.
    pub removed: Vec<String>,
    /// Such files changed since Cabin installed them: left in place,
    /// no longer owned.
    pub left: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("cannot read the install record {}: {reason}", path.display())]
    Record { path: PathBuf, reason: String },
    /// Files in the way, each with the package that owns it, if one
    /// does.
    #[error("{}", collisions(.root, .files))]
    Collision {
        root: PathBuf,
        files: Vec<(String, Option<String>)>,
    },
    #[error(
        "`{file}` differs only in case from `{other}` of package `{owner}`, and a root holds one of the two"
    )]
    Case {
        file: String,
        other: String,
        owner: String,
    },
    #[error("`{0}` does not name a file below the root's `bin`, `lib`, or `include`")]
    Outside(String),
    #[error(
        "a registry package is installed with the profile `dev` or `release`, not `{0}`; for a profile that the package defines, install it from a copy of its sources with `--path`"
    )]
    Profile(String),
    #[error("package `{0}` is not installed")]
    NotInstalled(String),
    #[error("package `{package}` did not install `{file}`")]
    NotOwned { package: String, file: String },
    #[error("{}", modified(.0))]
    Modified(Vec<PathBuf>),
    #[error(
        "{} is a link, which `cabin install --lib` does not follow; put what it leads to in its place",
        .0.display()
    )]
    Link(PathBuf),
    #[error(
        "{} is a link, which Cabin does not follow below an install root; put what it leads to in its place",
        .0.display()
    )]
    LinkInRoot(PathBuf),
    #[error(
        "`{library}` cannot be installed: neither a CMake package nor a pkg-config file can hold `{value}`"
    )]
    Unheld { library: String, value: String },
    #[error(
        "`{library}` cannot be installed: the `{field}` line of its pkg-config file would be longer than 32 KiB, which pkg-config does not read as one line"
    )]
    LineTooLong { library: String, field: String },
    #[error("cannot install C++ module `{name}`: {reason}")]
    Module { name: String, reason: String },
    #[error(transparent)]
    Collation(#[from] cabin_ninja::CollateError),
    #[error("{} is not named in UTF-8", .0.display())]
    NotUtf8(PathBuf),
    #[error("{} and {} would both be installed as `{to}`", first.display(), second.display())]
    SamePath {
        first: PathBuf,
        second: PathBuf,
        to: String,
    },
}

fn collisions(root: &Path, files: &[(String, Option<String>)]) -> String {
    let lines: Vec<String> = files
        .iter()
        .map(|(name, owner)| {
            let path = root.join(name);
            match owner {
                Some(owner) => format!("{} belongs to package `{owner}`", path.display()),
                None => format!("{} exists and Cabin did not install it", path.display()),
            }
        })
        .collect();
    lines.join("\n")
}

fn modified(files: &[PathBuf]) -> String {
    let lines: Vec<String> = files
        .iter()
        .map(|path| format!("{} changed since Cabin installed it", path.display()))
        .collect();
    lines.join("\n")
}

/// An install root.
#[derive(Debug, Clone)]
pub struct Root {
    dir: PathBuf,
}

impl Root {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the root's executables are.
    pub fn bin(&self) -> PathBuf {
        self.dir.join("bin")
    }

    fn state(&self) -> PathBuf {
        self.dir.join(".cabin-install")
    }

    fn record(&self) -> PathBuf {
        self.state().join("installs.json")
    }

    /// The installed packages, by name.  A root nothing was installed
    /// into has none.
    ///
    /// # Errors
    /// [`Error::Io`] or [`Error::Record`] when the record cannot be
    /// read.
    pub fn packages(&self) -> Result<Vec<Package>, Error> {
        let path = self.record();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(Error::Io { path, source }),
        };
        let mut record: Record = serde_json::from_slice(&bytes).map_err(|err| Error::Record {
            path: path.clone(),
            reason: err.to_string(),
        })?;
        match record.version {
            RECORD_VERSION => {}
            1 => {
                for file in record.packages.iter_mut().flat_map(|p| &mut p.files) {
                    file.path.insert_str(0, "bin/");
                }
            }
            version => {
                return Err(Error::Record {
                    path,
                    reason: format!("it is version {version}, not {RECORD_VERSION}"),
                });
            }
        }
        let mut owned = record.packages.iter().flat_map(|p| &p.files);
        if let Some(file) = owned.find(|f| !inside(&f.path)) {
            return Err(Error::Record {
                path,
                reason: Error::Outside(file.path.clone()).to_string(),
            });
        }
        Ok(record.packages)
    }

    fn write(&self, mut packages: Vec<Package>) -> Result<(), Error> {
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        let mut bytes = serde_json::to_vec_pretty(&Record {
            version: RECORD_VERSION,
            packages,
        })
        .expect("the record is plain data");
        bytes.push(b'\n');
        let path = self.record();
        match cabin_fs::write_atomic(&path, &bytes) {
            // The new record can be in place when making it durable
            // fails: the change is then made, and is not to be undone.
            Err(_) if fs::read(&path).is_ok_and(|now| now == bytes) => Ok(()),
            written => written.map_err(|source| Error::Io { path, source }),
        }
    }

    /// Install `files`, each an [`InstalledFile::path`] and the built
    /// file to copy there, as `package`'s, replacing what the root has
    /// of an earlier installation of the package.  `package.files` is
    /// ignored: the record gets what was installed.  `on_wait` runs
    /// once before waiting for another command to finish with the
    /// root.
    ///
    /// # Errors
    /// [`Error::Collision`], with nothing changed, when a path is
    /// taken by another package or by a file Cabin did not install,
    /// unless `force`, which takes the path over.  [`Error::Case`]
    /// when a path differs only in case from one the root has or is
    /// getting.  [`Error::Outside`] for a path that is not below the
    /// root's `bin`, `lib`, or `include`.  Any other error leaves the root's
    /// files and the record as they were.
    pub fn install(
        &self,
        mut package: Package,
        files: &[(String, PathBuf)],
        force: bool,
        on_wait: impl FnOnce(),
    ) -> Result<Installed, Error> {
        if let Some((path, _)) = files.iter().find(|(path, _)| !inside(path)) {
            return Err(Error::Outside(path.clone()));
        }
        let _lock = self.lock(on_wait)?;
        let dir = &self.dir;
        let mut packages = self.packages()?;
        let earlier = packages
            .iter()
            .position(|p| p.name == package.name)
            .map_or_default(|index| packages.remove(index).files);
        // Names that differ only in case are one file where the file
        // system ignores case, so a root holds one of them everywhere.
        // In one pass: a library's headers are thousands of names.
        let mut named: HashMap<String, (&String, &String)> = packages
            .iter()
            .flat_map(|p| p.files.iter().map(move |f| (&p.name, &f.path)))
            .chain(earlier.iter().map(|f| (&package.name, &f.path)))
            .map(|(owner, name)| (name.to_lowercase(), (owner, name)))
            .collect();
        // shortcut: names that only Unicode normalization or full case
        // folding make one (composed and decomposed letters, `σ` and
        // `ς`), which APFS also takes for one name, are not compared;
        // add both when a package ships such a pair.
        for (name, _) in files {
            let first = named.insert(name.to_lowercase(), (&package.name, name));
            if let Some((owner, other)) = first.filter(|(_, other)| *other != name) {
                return Err(Error::Case {
                    file: name.clone(),
                    other: other.clone(),
                    owner: owner.clone(),
                });
            }
        }
        self.refuse_links_to(files, &earlier)?;
        let mut done = Installed::default();
        let mut taken = Vec::new();
        for (name, _) in files {
            let path = dir.join(name);
            // Replacing a directory would delete what it holds.
            if path.symlink_metadata().is_ok_and(|at| at.is_dir()) {
                return io_at(&path, Err(io::ErrorKind::IsADirectory.into()));
            }
            if earlier.iter().any(|f| f.path == *name) {
                done.replaced.push(name.clone());
                continue;
            }
            let owner = packages
                .iter()
                .find(|p| p.files.iter().any(|f| f.path == *name));
            if owner.is_some() || exists(&path) {
                taken.push((name.clone(), owner.map(|p| p.name.clone())));
                done.replaced.push(name.clone());
            } else {
                done.added.push(name.clone());
            }
        }
        if !taken.is_empty() && !force {
            return Err(Error::Collision {
                root: dir.clone(),
                files: taken,
            });
        }
        for other in &mut packages {
            other
                .files
                .retain(|f| files.iter().all(|(name, _)| *name != f.path));
        }
        packages.retain(|p| !p.files.is_empty());

        let mut out: Vec<&str> = done
            .replaced
            .iter()
            .map(String::as_str)
            .filter(|name| exists(&dir.join(name)))
            .collect();
        for stale in &earlier {
            if files.iter().any(|(name, _)| *name == stale.path) {
                continue;
            }
            match state_of(&dir.join(&stale.path), &stale.sha256)? {
                State::Changed => done.left.push(stale.path.clone()),
                State::Unchanged => {
                    out.push(&stale.path);
                    done.removed.push(stale.path.clone());
                }
                State::Gone => {}
            }
        }

        let tmp = self.tmp()?;
        let staged: Vec<(PathBuf, &str)> = files
            .iter()
            .enumerate()
            .map(|(index, (name, _))| (tmp.join(format!("new-{index}")), name.as_str()))
            .collect();
        let changed = copy_to(&staged, files).and_then(|installed| {
            package.files = installed;
            packages.push(package);
            swap(dir, &tmp, &out, &staged, || self.write(packages))
        });
        // `tmp` is new and the lock is held, so nobody else has files of
        // these names in it.  Verus has no model of the file system;
        // `a_failed_installation_leaves_no_copies` covers this.
        if changed.is_err() {
            for (copy, _) in &staged {
                let _ = fs::remove_file(copy);
            }
            // It stays with a replaced file that could not be put back.
            let _ = fs::remove_dir(&tmp);
        }
        changed?;
        prune(dir, &done.removed);
        self.sweep();
        Ok(done)
    }

    /// Remove `package`'s files, or only those `files` names by
    /// [`InstalledFile::path`], and return the paths removed from the
    /// record.  A file already gone is fine.
    ///
    /// # Errors
    /// [`Error::Modified`], with nothing removed, when a file is not
    /// the one Cabin installed.
    pub fn uninstall(
        &self,
        package: &str,
        files: &[String],
        on_wait: impl FnOnce(),
    ) -> Result<Vec<String>, Error> {
        // A root nothing was installed into is not created to say so.
        if !exists(&self.record()) {
            return Err(Error::NotInstalled(package.to_owned()));
        }
        let _lock = self.lock(on_wait)?;
        let dir = &self.dir;
        let mut packages = self.packages()?;
        let index = packages
            .iter()
            .position(|p| p.name == package)
            .ok_or_else(|| Error::NotInstalled(package.to_owned()))?;
        let owned = &mut packages[index].files;
        if let Some(file) = files
            .iter()
            .find(|path| owned.iter().all(|f| f.path != **path))
        {
            return Err(Error::NotOwned {
                package: package.to_owned(),
                file: file.clone(),
            });
        }
        let (gone, kept): (Vec<InstalledFile>, Vec<InstalledFile>) = std::mem::take(owned)
            .into_iter()
            .partition(|f| files.is_empty() || files.contains(&f.path));
        self.refuse_links_to(&[], &gone)?;
        let mut out = Vec::new();
        let mut changed = Vec::new();
        for file in &gone {
            let path = dir.join(&file.path);
            match state_of(&path, &file.sha256)? {
                State::Changed => changed.push(path),
                State::Unchanged => out.push(file.path.as_str()),
                State::Gone => {}
            }
        }
        if !changed.is_empty() {
            return Err(Error::Modified(changed));
        }
        if kept.is_empty() {
            packages.remove(index);
        } else {
            packages[index].files = kept;
        }
        let tmp = self.tmp()?;
        swap(dir, &tmp, &out, &[], || self.write(packages))?;
        prune(dir, &out);
        self.sweep();
        Ok(gone.into_iter().map(|f| f.path).collect())
    }

    /// Refuse a link at any directory between the root and each of the
    /// files to install and the files a package owns.
    fn refuse_links_to(
        &self,
        files: &[(String, PathBuf)],
        owned: &[InstalledFile],
    ) -> Result<(), Error> {
        let names = files.iter().map(|(name, _)| name);
        for name in names.chain(owned.iter().map(|file| &file.path)) {
            let parent = Path::new(name).parent().unwrap_or(Path::new(""));
            self.refuse_links(&self.dir.join(parent))?;
        }
        Ok(())
    }

    /// Refuse a link at any component of `path` below the root.
    fn refuse_links(&self, path: &Path) -> Result<(), Error> {
        match cabin_fs::first_symlink_below(&self.dir, path) {
            Ok(None) => Ok(()),
            Ok(Some(link)) => Err(Error::LinkInRoot(link)),
            // Nothing is below a file, which a change may move away.
            Err(err) if err.kind() == io::ErrorKind::NotADirectory => Ok(()),
            Err(source) => Err(Error::Io {
                path: path.to_owned(),
                source,
            }),
        }
    }

    /// Held until the returned file is dropped.
    fn lock(&self, on_wait: impl FnOnce()) -> Result<File, Error> {
        let state = self.state();
        let path = state.join("lock");
        self.refuse_links(&path)?;
        io_at(&state, fs::create_dir_all(&state))?;
        let file = io_at(&path, cabin_fs::open_lock_file(&path))?;
        let locked = match file.try_lock() {
            Ok(()) => Ok(()),
            Err(TryLockError::WouldBlock) => {
                on_wait();
                file.lock()
            }
            Err(TryLockError::Error(err)) => Err(err),
        };
        io_at(&path, locked)?;
        Ok(file)
    }

    /// A new, empty directory for one change's files.
    fn tmp(&self) -> Result<PathBuf, Error> {
        let tmp = self.state().join("tmp");
        self.refuse_links(&tmp)?;
        io_at(&tmp, fs::create_dir_all(&tmp))?;
        // A directory an earlier change left cannot be reused: on
        // Windows it may hold a replaced executable that still runs.
        let mut n = 0u32;
        loop {
            let dir = tmp.join(n.to_string());
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(dir),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => n += 1,
                Err(source) => return Err(Error::Io { path: dir, source }),
            }
        }
    }

    /// Delete what finished and interrupted changes left in `tmp/`,
    /// as far as the system allows: Windows keeps a running
    /// executable until its last process exits.
    fn sweep(&self) {
        let _ = fs::remove_dir_all(self.state().join("tmp"));
    }
}

/// Whether `path` names a file a package may own: one below the root's
/// `bin`, `lib`, or `include`, spelled with one `/` between components
/// and nothing else.  Nothing else in the root is a package's, Cabin's
/// own directory under any spelling least of all.
fn inside(name: &str) -> bool {
    let path = Path::new(name);
    // The name must be spelled as its components, so that what is
    // checked is what is opened.
    let spelled: Vec<_> = path
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect();
    let mut components = path.components();
    let top = components.next().and_then(|top| top.as_os_str().to_str());
    matches!(top, Some("bin" | "lib" | "include"))
        && components.next().is_some()
        && spelled.join("/") == name
        && cabin_fs::path::is_safe_relative_path(path)
}

/// Remove the directories that removing `paths` emptied, but for
/// those directly in `dir`: `bin/` and its like stay.
fn prune(dir: &Path, paths: &[impl AsRef<str>]) {
    let nested = |parent: &&Path| parent.parent().is_some_and(|up| up.file_name().is_some());
    for path in paths {
        let parents = Path::new(path.as_ref()).ancestors().skip(1);
        for parent in parents.take_while(nested) {
            let parent = dir.join(parent);
            // Windows removes a junction whatever it leads to holds.
            let linked = !parent.symlink_metadata().is_ok_and(|at| at.is_dir());
            // Not empty, or not ours to judge: it stays.
            if linked || fs::remove_dir(parent).is_err() {
                break;
            }
        }
    }
}

/// Copy the built file of each of `files` to its place in `staged`, and
/// return what the record says of them.
fn copy_to(
    staged: &[(PathBuf, &str)],
    files: &[(String, PathBuf)],
) -> Result<Vec<InstalledFile>, Error> {
    let mut installed = Vec::with_capacity(files.len());
    for ((copy, _), (name, built)) in staged.iter().zip(files) {
        io_at(built, fs::copy(built, copy))?;
        installed.push(InstalledFile {
            path: name.clone(),
            sha256: io_at(copy, sha256(copy))?,
        });
    }
    installed.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(installed)
}

/// Rename each of `out` from `dir` into `tmp` and each of `staged`
/// into `dir`, then run `record`.  When a step fails, the renames
/// made are undone and its error returned.
fn swap(
    dir: &Path,
    tmp: &Path,
    out: &[&str],
    staged: &[(PathBuf, &str)],
    record: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    let mut renamed: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut rename = |from: PathBuf, to: PathBuf| {
        io_at(&to, fs::rename(&from, &to))?;
        renamed.push((from, to));
        Ok(())
    };
    let moved = out
        .iter()
        .enumerate()
        .try_for_each(|(index, name)| rename(dir.join(name), tmp.join(format!("old-{index}"))))
        .and_then(|()| {
            staged.iter().try_for_each(|(copy, name)| {
                let to = dir.join(name);
                let parent = to.parent().expect("a file of the root");
                io_at(parent, fs::create_dir_all(parent))?;
                rename(copy.clone(), to)
            })
        });
    let result = moved.and_then(|()| record());
    if result.is_err() {
        // The first failure is the one to report.
        let undo = |renames: &[(PathBuf, PathBuf)]| {
            for (from, to) in renames.iter().rev() {
                // The pruning below may have taken an old file's directory.
                if let Some(parent) = from.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::rename(to, from);
            }
        };
        let (old, new) = renamed.split_at(renamed.len().min(out.len()));
        undo(new);
        // A directory made for a new file may be where an old file was.
        let made: Vec<&str> = staged.iter().map(|(_, name)| *name).collect();
        prune(dir, &made);
        undo(old);
    }
    result
}

/// Whether anything is at `path`, a dangling symbolic link included.
fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn sha256(path: &Path) -> io::Result<String> {
    File::open(path).and_then(cabin_core::hash::hash_reader)
}

/// What is where Cabin installed a file.
enum State {
    Gone,
    Unchanged,
    Changed,
}

/// Compare what is at `path` with the file whose SHA-256 is `recorded`.
/// Cabin installs regular files, so anything else has changed, whatever
/// is recorded, and is not read.
fn state_of(path: &Path, recorded: &str) -> Result<State, Error> {
    if path.symlink_metadata().is_ok_and(|at| !at.is_file()) {
        return Ok(State::Changed);
    }
    match sha256(path) {
        Ok(hash) if hash == recorded => Ok(State::Unchanged),
        Ok(_) => Ok(State::Changed),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(State::Gone),
        Err(source) => Err(Error::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

fn io_at<T>(path: &Path, result: io::Result<T>) -> Result<T, Error> {
    result.map_err(|source| Error::Io {
        path: path.to_owned(),
        source,
    })
}
