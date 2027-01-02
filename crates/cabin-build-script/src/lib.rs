//! Run a package's build script and read what it reports.
//!
//! A package's build script is the `build.c` or `build.cpp` in its root
//! ([`find`]).  `cabin-build` plans the script's executable and applies
//! what the script reports; this crate lies between the two: [`run`]
//! starts the built executable and reads its result file ([`result`]),
//! and [`load`] answers from the last run while nothing that run
//! depended on has changed.
//!
//! A script is code the package supplies, so it runs only under
//! `cabin-sandbox`, and [`run`] fails where that cannot confine it.
//! The script gets:
//!
//! - to read: its own executable, the build-dependency executables it
//!   may run, and each file and directory in the package's root, but for
//!   symlinks, what a package archive leaves out by name (`.git`,
//!   `build`, ...), and what holds the build directory.  The root's own
//!   listing is not among them.  And each directory a `CABIN_SDK_*`
//!   variable names, unless it holds the package's root or the build
//!   directory, or its path leads through one of them;
//! - to write: four directories of its own in [`Script::dir`], made
//!   anew for each run: `out` (`CABIN_OUT_DIR`), `result` (holding
//!   `CABIN_RESULT_FILE`), `home`, and `tmp`;
//! - the environment [`cabin_env::build_script_env`] builds, and the
//!   package's root as its working directory.  On Windows, `TEMP` and
//!   `TMP` name a directory Windows makes for the run instead of `tmp`.
//!
//! A registry package's script may leave no entry whose name ends in
//! `.gch`, in any letter case, in those four: GCC reads such a file in
//! place of the header it is named after.  [`run`] refuses a run that
//! leaves one.  A registry package's run that does not succeed leaves
//! none of the four, and [`remove_unfinished`] removes them where a run
//! never finished.
//!
//! Beside those four, [`Script::dir`] holds what the script cannot
//! open: `stdout` and `stderr`, what the last run printed, and `stamp`,
//! the last successful run's result under the key of what that run
//! depended on, or under none if an input was saved meanwhile.
//!
//! Limits:
//!
//! - `cabin-sandbox` leaves some places readable whatever is granted
//!   (on macOS, all but where user data lives).  In a package there,
//!   the names an archive leaves out stay unreadable, but what holds
//!   the build directory does not.
//! - On Windows, a volume that keeps no access-control lists stays
//!   readable and writable, even where one of those names leads to it,
//!   unless Windows itself closes the drive to the script.  Nothing on
//!   it can be granted, so a package or build directory there fails.
//! - A program that opens its standard output or error again by name
//!   (`/dev/stderr`) is refused: both lead outside what it reaches.
//! - Only the run is confined.  What a script generates is compiled as
//!   the package's own sources are, with the user's access.
//!
//! Crate boundaries: this crate neither plans nor builds, does not
//! choose the order scripts run in, and prints nothing.  A caller holds
//! the build directory's lock around [`run`] and [`load`].

mod library;
pub use library::loads_at_run_time;
pub mod result;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File, FileTimes, Metadata};
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::{SystemTime, UNIX_EPOCH};

use cabin_build::BuildScriptOutput;
use cabin_build::layout::{BUILD_SCRIPT_DIR, BUILD_SCRIPT_OUT_DIR, BUILD_SCRIPT_STAMP};
use cabin_core::hash::{hash_reader, hex_digest};
use cabin_core::{
    Package, TargetPlatform, escape_control_chars, escape_control_chars_keeping_lines,
};
use cabin_env::build_script::names_sdk;
use cabin_env::{
    BuildScriptEnvError, BuildScriptEnvInputs, BuildScriptToolchain, build_script_env,
};
use cabin_sandbox::{Confinement, SandboxError};
use camino::{Utf8Path, Utf8PathBuf};
use sha2::{Digest as _, Sha256};
use thiserror::Error;
#[cfg(verus_only)]
use vstd::pervasive::FnWithRequiresEnsures as _;
use vstd::prelude::verus;
#[cfg(verus_only)]
use vstd::prelude::{Seq, SpecAdd, SpecOrd, View, int};

use result::{Invalid, Regions, left_out};

#[cfg(test)]
mod tests;

/// The directories in [`Script::dir`] a script writes: its output, the
/// one holding its result file, its home, and its temporary files.
const OWNED: [&str; 4] = [BUILD_SCRIPT_OUT_DIR, "result", "home", "tmp"];
const RESULT_FILE: &str = "result";

/// What a build script reported for each target of its package, by the
/// target's name.
pub type Outputs = BTreeMap<String, BuildScriptOutput>;

/// One build script to run: a package's, for one of the contexts the
/// package is built in.
#[derive(Debug, Clone, Copy)]
pub struct Script<'a> {
    pub package: &'a Package,
    /// Whether the package comes from a registry, whose script may not
    /// leave a `.gch` behind.
    pub registry: bool,
    /// The features of the package this build enables.
    pub features: &'a BTreeSet<String>,
    /// The package's root, the directory of its manifest.
    pub root: &'a Utf8Path,
    /// Neither the package's root nor a directory above it: the build
    /// directory is Cabin's, and no package lies in it.
    pub build_dir: &'a Utf8Path,
    /// The package's [`cabin_build::layout::BUILD_SCRIPT_DIR`] in the
    /// context the script prepares, as an absolute path.
    pub dir: &'a Utf8Path,
    /// The script, built.
    pub executable: &'a Utf8Path,
    pub profile: &'a str,
    /// The platform the script prepares the package for.
    pub platform: &'a TargetPlatform,
    /// Whether the package's compiler takes MSVC-style commands.
    pub msvc: bool,
    /// The [`TargetPlatform::arch`] the package's compilers build for,
    /// which is not `platform`'s when a build without `--target` runs a
    /// compiler for another machine.
    pub machine: &'a str,
    /// The compilers and archiver building the package.
    pub toolchain: &'a BuildScriptToolchain,
    /// What tells those tools from other versions of them at the same
    /// paths: a script that built with them runs again for another.
    pub toolchain_identity: &'a str,
    /// The build-dependency executables the script may run, by target
    /// name.
    pub tools: &'a [(String, Utf8PathBuf)],
    /// Cabin's own environment, of which the script keeps what
    /// [`cabin_env::build_script::build_script_env`] passes on.
    pub inherited: &'a [(OsString, OsString)],
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("`{0}` holds both `build.c` and `build.cpp`; a package has one build script")]
    Ambiguous(Utf8PathBuf),
    #[error(
        "`{0}`, the root of a package with a build script, lies in the build directory, which a build script does not read; choose another build directory"
    )]
    PackageInBuildDir(Utf8PathBuf),
    #[error(transparent)]
    Env(#[from] BuildScriptEnvError),
    /// [`SandboxError::Unavailable`] when the script could not be
    /// confined, and so was not run.
    #[error(transparent)]
    Sandbox(#[from] SandboxError),
    #[error("failed to {action} {}", shown(path))]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// `stderr` is the end of what the script printed there, escaped
    /// for the terminal.
    #[error(
        "the build script failed ({status}); its standard error is in `{}`{}",
        log.display(),
        if stderr.is_empty() { String::new() } else { format!(" and ends:\n{stderr}") }
    )]
    Failed {
        status: ExitStatus,
        stderr: String,
        log: PathBuf,
    },
    #[error(
        "the build script left `{}`, which is not a file or directory of its own: it is a link, a file under a second name, or a special file",
        shown(.0)
    )]
    Link(PathBuf),
    #[error("{run}; what it left could not be removed")]
    Left {
        run: Box<Error>,
        #[source]
        removal: Box<Error>,
    },
    #[error(
        "the build script left `{}`: nothing a registry package's build script leaves may have a name ending in `.gch`",
        shown(.0)
    )]
    PrecompiledHeader(PathBuf),
    #[error("line {line} of the build script's result file: {invalid}")]
    Result { line: usize, invalid: Invalid },
}

/// A path a script may have named, escaped for the terminal.
fn shown(path: &Path) -> String {
    escape_control_chars(&path.display().to_string())
}

/// The build script of the package in `root`: `build.c` or `build.cpp`,
/// as the root's listing spells it, so one file is a build script on
/// every file system or on none.  A directory of the name is not
/// one, as it is not to `cabin package`.
///
/// # Errors
/// [`Error::Ambiguous`] when the root holds both, and [`Error::Io`]
/// when it cannot be listed.
pub fn find(root: &Utf8Path) -> Result<Option<&'static str>, Error> {
    let mut found = None;
    for entry in fs::read_dir(root).map_err(failed("read", root.as_std_path()))? {
        let entry = entry.map_err(failed("read", root.as_std_path()))?;
        let name = entry.file_name();
        if let Some(script) = ["build.c", "build.cpp"]
            .into_iter()
            .find(|script| name == *script)
            && !entry.file_type().is_ok_and(|kind| kind.is_dir())
            && found.replace(script).is_some()
        {
            return Err(Error::Ambiguous(root.to_owned()));
        }
    }
    Ok(found)
}

verus! {

/// The first line binds the times we may restore. The second
/// binds that digest and the exact report to this run's inputs.
fn split_stamp(stamp: &[u8]) -> (parts: Option<(&[u8], &[u8])>)
    ensures
        parts is Some <==> stamp.len() > 64 && stamp@[64] == b'\n',
        parts matches Some((outputs, rest)) ==> outputs@.len() == 64
            && stamp@ == outputs@.push(b'\n') + rest@,
{
    if stamp.len() <= 64 || stamp[64] != b'\n' {
        return None;
    }
    let (outputs, rest) = stamp.split_at(64);
    let rest = rest.split_at(1).1;
    assert(stamp@ =~= outputs@.push(b'\n') + rest@);
    Some((outputs, rest))
}

/// The entire line up to `end` must be the expected digest.
fn matches_key(stamp: &[u8], end: usize, key: &[u8]) -> (reuse: bool)
    ensures
        reuse <==> end < stamp.len() && end == key.len()
            && stamp@ == key@.push(b'\n') + stamp@.skip(end + 1),
{
    if end >= stamp.len() || end != key.len() || stamp[end] != b'\n' {
        return false;
    }
    let same = stamp.starts_with(key);
    proof {
        if same {
            assert(stamp@ =~= key@.push(b'\n') + stamp@.skip(end + 1));
        } else if stamp@ == key@.push(b'\n') + stamp@.skip(end + 1) {
            assert forall|i: int| 0 <= i < end implies #[trigger] stamp@[i] == key@[i] by {
                assert(stamp@[i] == key@.push(b'\n')[i]);
            }
        }
    }
    same
}

/// The key for the stamp of a run.  If an input was `saved` while the
/// script ran, `key` is of content that the script may not have read.
/// An input that cannot be looked at, as when it is gone by now, counts
/// as saved.  The empty line kept then never [`matches_key`], so
/// [`load`] has no answer, but the next run still knows the times of the
/// outputs.
fn key_to_keep<'a, E>(key: &'a [u8], saved: &Result<bool, E>) -> (kept: &'a [u8])
    ensures
        kept@ == if *saved matches Ok(false) { key@ } else { Seq::empty() },
{
    match saved {
        Ok(false) => key,
        _ => &[],
    }
}

} // verus!

/// What `script` reported when it last ran, or `None` if that run
/// failed or one of these changed since it started:
///
/// - Cabin, the script's executable, or its environment;
/// - an executable it may run, or the compilers and archiver it is told;
/// - a file it read: each one that its `rerun-if-changed` lines name,
///   compared by content, or without such a line all it may read of the
///   package, compared by size and modification time;
/// - its output, compared by size and modification time.
///
/// A symlink beneath a directory is compared by where it points, not by
/// what that leads to.  Only a file's time tells that it changed while
/// the script ran.  The result is checked again as after the run.
pub fn load(script: &Script<'_>) -> Option<Outputs> {
    let stamp = fs::read(script.dir.join(BUILD_SCRIPT_STAMP)).ok()?;
    let (outputs, stamp) = split_stamp(&stamp)?;
    let end = stamp.iter().position(|byte| *byte == b'\n')?;
    let (env, regions) = script.prepare().ok()?;
    let text = &stamp[end + 1..];
    let report = result::parse(text, script, &regions).ok()?;
    let key = key(
        &env,
        &regions,
        script.toolchain_identity,
        &report.inputs,
        outputs,
        text,
    )
    .ok()?;
    matches_key(stamp, end, key.as_bytes()).then_some(report.targets)
}

/// Run `script` confined and return what it reported.  [`load`] answers
/// from this run afterwards, unless an input was saved during it.
///
/// # Errors
/// [`Error::Sandbox`] when the script cannot be confined or started,
/// [`Error::Failed`] when it does not exit successfully,
/// [`Error::Link`], [`Error::PrecompiledHeader`], and [`Error::Result`]
/// when what it left is refused,
/// [`Error::Env`] when two names would share one of its variables,
/// [`Error::Left`], [`Error::PackageInBuildDir`], and [`Error::Io`].
pub fn run(script: &Script<'_>) -> Result<Outputs, Error> {
    let dir = script.dir.as_std_path();
    fs::create_dir_all(dir).map_err(failed("create", dir))?;
    let (env, regions) = script.prepare()?;
    let dir = &regions.dir;
    // A run that fails leaves no result, whatever it leaves in `out`.
    let stamp = dir.join(BUILD_SCRIPT_STAMP);
    let last = fs::read(&stamp).unwrap_or_default();
    removed(&stamp, fs::remove_file(&stamp))?;
    let mut before = snapshot(&regions.out);
    // An older copy can already contain what the script is about
    // to write. Its date says nothing about the last successful run.
    let outputs = identity(&before);
    if !matches_key(&last, outputs.len(), outputs.as_bytes()) {
        before.clear();
    }
    let owned = OWNED.map(|name| dir.join(name));
    // Removed, not emptied: on Windows a program can leave a junction
    // where a directory it wrote stood empty, and a run granted that
    // path is granted where the junction leads.
    remove_owned(dir)?;
    for path in &owned {
        fs::create_dir(path).map_err(failed("create", path))?;
    }
    // A time before the start, by the clock that dates files, which can
    // be behind [`SystemTime::now`].
    let new = fs::metadata(&regions.out).and_then(|new| new.modified());
    let made = new.map_err(failed("read the modification time of", &regions.out))?;
    let [stdout, stderr] = ["stdout", "stderr"].map(|name| dir.join(name));
    let create = |path: &Path| File::create(path).map_err(failed("write", path));
    let confinement = Confinement {
        program: regions.executable.clone(),
        args: Vec::new(),
        current_dir: regions.root.clone(),
        env: env
            .iter()
            .map(|(name, value)| (name.into(), value.clone()))
            .collect(),
        read: regions.readable()?,
        write: owned.to_vec(),
        hidden: regions.hidden()?,
        stdout: create(&stdout)?,
        stderr: create(&stderr)?,
    };
    let started = SystemTime::now();
    let finished = cabin_sandbox::run(confinement)
        .map_err(Error::from)
        .and_then(|status| {
            if !status.success() {
                return Err(Error::Failed {
                    status,
                    stderr: tail(&stderr),
                    log: stderr,
                });
            }
            accept(script, &env, &regions, &before, made, started)
        });
    match finished {
        // No stamp keeps a compile from naming a file that stays.
        Err(run) if script.registry => Err(match remove_owned(dir) {
            Ok(()) => run,
            Err(removal) => Error::Left {
                run: Box::new(run),
                removal: Box::new(removal),
            },
        }),
        finished => finished,
    }
}

/// Check what a script that exited successfully left, and keep its
/// result.  The directories it wrote were `made` right before it
/// `started`.
fn accept(
    script: &Script<'_>,
    env: &BTreeMap<String, OsString>,
    regions: &Regions,
    before: &Snapshot,
    made: SystemTime,
    started: SystemTime,
) -> Result<Outputs, Error> {
    let owned = OWNED.map(|name| regions.dir.join(name));
    let [out, result_dir, ..] = &owned;
    scan(out)?;
    scan(result_dir)?;
    if script.registry {
        refuse_precompiled_headers(&owned)?;
    }
    let result_file = result_dir.join(RESULT_FILE);
    let text = match fs::read(&result_file) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(failed("read", &result_file)(error));
        }
        text => text.unwrap_or_default(),
    };
    let report = result::parse(&text, script, regions)
        .map_err(|(line, invalid)| Error::Result { line, invalid })?;
    let outputs = restore(out, before, started)?;
    let key = key(
        env,
        regions,
        script.toolchain_identity,
        &report.inputs,
        outputs.as_bytes(),
        &text,
    )?;
    // Asked after the key was taken: what is saved from here on does
    // not match it.
    let saved = saved_since(made, regions, &report.inputs);
    let key = key_to_keep(key.as_bytes(), &saved);
    let stamp = regions.dir.join(BUILD_SCRIPT_STAMP);
    let record = [outputs.as_bytes(), b"\n", key, b"\n", &text].concat();
    cabin_fs::write_atomic(&stamp, record).map_err(failed("write", &stamp))?;
    Ok(report.targets)
}

/// Remove, beneath the profile directory `profile_dir`, the four
/// directories of each package's script, in either context, that holds
/// no stamp: what a run that did not finish left.  The caller holds the
/// profile directory's lock, so no script of it is running.
///
/// # Errors
/// [`Error::Io`].
pub fn remove_unfinished(profile_dir: &Path) -> Result<(), Error> {
    for build_context in [false, true] {
        let packages = cabin_build::layout::packages_dir(profile_dir, build_context);
        for package in directories(&packages)? {
            // A scoped package is one level further down, and its scope
            // may share a name with a package.
            let scoped = directories(&package)?;
            for dir in std::iter::once(package).chain(scoped) {
                let script = dir.join(BUILD_SCRIPT_DIR);
                if fs::symlink_metadata(&script).is_ok()
                    && fs::symlink_metadata(script.join(BUILD_SCRIPT_STAMP)).is_err()
                {
                    remove_owned(&script)?;
                }
            }
        }
    }
    Ok(())
}

/// The directories in `dir` that can be a package's or a scope's, whose
/// names start with no `.`; none when there is no `dir`.
fn directories(dir: &Path) -> Result<Vec<PathBuf>, Error> {
    let entries = match fs::read_dir(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.map_err(failed("read", dir))?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(failed("read", dir))?;
        if entry.file_type().map_err(failed("read", dir))?.is_dir()
            && !entry.file_name().as_encoded_bytes().starts_with(b".")
        {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// Remove the directories a script writes in `dir`, a [`Script::dir`].
/// Each is tried, and the first failure returned.
fn remove_owned(dir: &Path) -> Result<(), Error> {
    let mut first = Ok(());
    for path in OWNED.map(|name| dir.join(name)) {
        #[cfg(unix)]
        make_listable(&path);
        first = first.and(removed(&path, fs::remove_dir_all(&path)));
    }
    first
}

/// Give the owner back the access a removal needs to `dir` and every
/// directory beneath it.  No link is followed, and what still cannot be
/// removed is the removal's to report.
#[cfg(unix)]
fn make_listable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let Ok(metadata) = fs::symlink_metadata(dir) else {
        return;
    };
    if !metadata.is_dir() {
        return;
    }
    let mode = metadata.permissions().mode();
    if mode & 0o700 != 0o700 {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o700));
    }
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        make_listable(&entry.path());
    }
}

impl Script<'_> {
    pub(crate) fn out(&self) -> Utf8PathBuf {
        self.dir.join(BUILD_SCRIPT_OUT_DIR)
    }

    /// The script's environment and its paths resolved, once
    /// [`Self::dir`] exists.
    pub(crate) fn prepare(&self) -> Result<(BTreeMap<String, OsString>, Regions), Error> {
        let real = |path: &Utf8Path| {
            cabin_fs::canonicalize(path).map_err(failed("read", path.as_std_path()))
        };
        let (root, build_dir, dir) = (real(self.root)?, real(self.build_dir)?, real(self.dir)?);
        if root.starts_with(&build_dir) {
            return Err(Error::PackageInBuildDir(self.root.to_owned()));
        }
        let tools = self
            .tools
            .iter()
            .map(|(_, tool)| real(tool))
            .collect::<Result<Vec<_>, _>>()?;
        let features: Vec<_> = self
            .package
            .features
            .features
            .keys()
            .map(|feature| (feature.as_str(), self.features.contains(feature)))
            .collect();
        let named: Vec<_> = self
            .tools
            .iter()
            .zip(&tools)
            .map(|((name, _), tool)| (name.as_str(), tool.as_path()))
            .collect();
        let [out, result, home, tmp] = OWNED.map(|name| dir.join(name));
        let inputs = BuildScriptEnvInputs {
            out_dir: &out,
            result_file: &result.join(RESULT_FILE),
            home: &home,
            tmp: &tmp,
            manifest_dir: &root,
            package_name: self.package.name.as_str(),
            package_version: &self.package.version.to_string(),
            profile: self.profile,
            target_os: &self.platform.os,
            target_arch: &self.platform.arch,
            target_family: &self.platform.family,
            target_env: &self.platform.env,
            msvc: self.msvc,
            toolchain: self.toolchain,
            features: &features,
            tools: &named,
        };
        let env = build_script_env(&inputs, self.inherited.iter().cloned())?;
        let offered: Vec<PathBuf> = env
            .iter()
            .filter(|(name, value)| names_sdk(name) && Path::new(value).is_absolute())
            .map(|(_, value)| value.into())
            .collect();
        let sdks = offered
            .iter()
            .flat_map(|sdk| [Some(sdk.clone()), cabin_fs::canonicalize(sdk).ok()])
            .flatten()
            .collect();
        let regions = Regions {
            executable: real(self.executable)?,
            root,
            build_dir,
            dir,
            out,
            tools,
            sdks,
            offered,
        };
        Ok((env, regions))
    }
}

impl Regions {
    /// The package's root, listed in name order: each entry's name and
    /// whether it is a plain file or directory.
    fn listing(&self) -> Result<Vec<(OsString, bool)>, Error> {
        let root = &self.root;
        let mut listing = Vec::new();
        for entry in fs::read_dir(root).map_err(failed("read", root))? {
            let entry = entry.map_err(failed("read", root))?;
            let kind = entry.file_type().map_err(failed("read", &entry.path()))?;
            listing.push((entry.file_name(), kind.is_dir() || kind.is_file()));
        }
        listing.sort();
        Ok(listing)
    }

    /// The entries of the package's root a run depends on, each with
    /// whether the script is granted it.  A symlink is not, as the grant
    /// would lead wherever it does, but a script can read through one
    /// that leads to what it is granted.
    fn entries(&self) -> Result<Vec<(PathBuf, bool)>, Error> {
        let listing = self.listing()?.into_iter();
        let read = listing.filter(|(name, _)| self.reads(name));
        Ok(read
            .map(|(name, plain)| (self.root.join(name), plain))
            .collect())
    }

    /// What a run depends on that named `inputs`: these, or with none
    /// all [`Self::entries`].
    fn read_by_run(&self, inputs: &[PathBuf]) -> Result<Vec<PathBuf>, Error> {
        if !inputs.is_empty() {
            return Ok(inputs.to_vec());
        }
        let entries = self.entries()?.into_iter();
        Ok(entries.map(|(path, _)| path).collect())
    }

    /// The paths the script may read.  A `CABIN_SDK_*` directory is
    /// one, but for these:
    ///
    /// - one whose path, as the user spelled it, leads through the
    ///   build directory, where a script could have put a link in its
    ///   way, or through the package's root, of which the script reads
    ///   only what [`Self::entries`] grants;
    /// - one that holds either, which a script reads neither of whole;
    /// - one where an entry [`Self::hidden`] hides leads: a hidden path
    ///   may hold no granted one.
    pub(crate) fn readable(&self) -> Result<Vec<PathBuf>, Error> {
        let programs = std::iter::once(&self.executable).chain(&self.tools);
        let entries = self.entries()?.into_iter();
        let granted = entries.filter_map(|(path, granted)| granted.then_some(path));
        let resolved = |path: &Path| cabin_fs::canonicalize(path).ok();
        let kept = [&self.root, &self.build_dir];
        let hidden: Vec<_> = self
            .hidden()?
            .iter()
            .filter_map(|path| resolved(path))
            .collect();
        let mut sdks: Vec<_> = self
            .offered
            .iter()
            .filter_map(|sdk| {
                let real = resolved(sdk).filter(|real| real.is_dir())?;
                let mut through = sdk.ancestors().filter_map(resolved);
                let apart = through.all(|part| kept.iter().all(|kept| !part.starts_with(kept)))
                    && kept.iter().all(|kept| !kept.starts_with(&real))
                    && hidden.iter().all(|hidden| !real.starts_with(hidden));
                apart.then_some(real)
            })
            .collect();
        sdks.sort();
        sdks.dedup();
        Ok(programs.cloned().chain(granted).chain(sdks).collect())
    }

    /// The entries of the root a package archive leaves out by name,
    /// which stay unread where the confinement itself leaves the package
    /// readable.  Taken from the listing, so that on a file system that
    /// ignores case `build` does not hide a `Build` the script is
    /// granted.  Without one that holds the build directory, or leads to
    /// what does: a hidden path may hold no granted one.
    pub(crate) fn hidden(&self) -> Result<Vec<PathBuf>, Error> {
        let listed = self.listing()?.into_iter().map(|(name, _)| name);
        Ok(listed
            .filter(|name| left_out(name))
            .map(|name| self.root.join(name))
            .filter(|path| {
                let leads = cabin_fs::canonicalize(path);
                !self.build_dir.starts_with(leads.as_ref().unwrap_or(path))
            })
            .collect())
    }
}

/// The key of everything a run's result depends on, [`load`]'s list.
fn key(
    env: &BTreeMap<String, OsString>,
    regions: &Regions,
    toolchain_identity: &str,
    inputs: &[PathBuf],
    outputs: &[u8],
    report: &[u8],
) -> Result<String, Error> {
    let mut key = Sha256::new();
    add(&mut key, env!("CARGO_PKG_VERSION"));
    add(&mut key, toolchain_identity);
    // Bind the saved snapshot without reading generated files on an idle build.
    add(&mut key, outputs);
    for (name, value) in env {
        add(&mut key, name);
        add(&mut key, value.as_encoded_bytes());
    }
    for program in std::iter::once(&regions.executable).chain(&regions.tools) {
        add(&mut key, hash(program)?);
    }
    let named = !inputs.is_empty();
    let read = regions.read_by_run(inputs)?;
    let watched = read.iter().map(|path| (path, named));
    for (path, by_content) in watched.chain([(&regions.out, false)]) {
        let mut entry = |path: &Path, metadata: &Metadata| {
            add(&mut key, path.as_os_str().as_encoded_bytes());
            // Each kind under its name, which says how many fields
            // follow, so no two trees share one list of fields.
            if metadata.is_file() && by_content {
                add(&mut key, "content");
                add(&mut key, hash(path)?);
            } else if metadata.is_file() {
                let modified = metadata.modified().ok();
                let since = modified.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
                add(&mut key, "stat");
                add(&mut key, metadata.len().to_string());
                add(
                    &mut key,
                    since.map_or(0, |since| since.as_nanos()).to_string(),
                );
            } else if let Ok(leads) = fs::read_link(path) {
                add(&mut key, "link");
                add(&mut key, leads.as_os_str().as_encoded_bytes());
            } else if metadata.is_dir() {
                add(&mut key, "directory");
            } else {
                add(&mut key, "other");
            }
            Ok(true)
        };
        walk_from(path, &mut entry)?;
    }
    // A changed or truncated report can still parse and name the same
    // inputs. Bind its exact bytes to the run. With a fixed-width suffix,
    // distinct reports require distinct keys absent a SHA-256 collision.
    key.update(Sha256::digest(report));
    Ok(hex_digest(&key.finalize()))
}

/// Whether an input was saved since `made`, by its time.  A time still to
/// come is not of a save: it would run the script in every build.  A
/// script that names no input also depends on what the root lists, where
/// an entry that is gone shows only in the time of the root.
///
/// Tested, not proven: Verus has no specification of `SystemTime`,
/// `Metadata` or a walk that looks at one entry after the other.  Assumes
/// that the filesystems of the inputs and of the build directory date
/// files by this system's clock, in equal steps, and that a save gives a
/// file a new time.
fn saved_since(made: SystemTime, regions: &Regions, inputs: &[PathBuf]) -> Result<bool, Error> {
    let mut saved = false;
    let mut look = |path: &Path, metadata: &Metadata| {
        let time = metadata.modified();
        let time = time.map_err(failed("read the modification time of", path))?;
        saved |= made <= time && time <= SystemTime::now();
        Ok(true)
    };
    if inputs.is_empty() {
        let root = &regions.root;
        look(root, &fs::metadata(root).map_err(failed("read", root))?)?;
    }
    for path in regions.read_by_run(inputs)? {
        walk_from(&path, &mut look)?;
    }
    Ok(saved)
}

/// Add one field to a key, closed by the byte no path or variable holds.
fn add(key: &mut Sha256, field: impl AsRef<[u8]>) {
    key.update(field);
    key.update([0]);
}

fn failed<'a>(action: &'static str, path: &'a Path) -> impl Fn(io::Error) -> Error + 'a {
    move |source| Error::Io {
        action,
        path: path.to_owned(),
        source,
    }
}

/// A removal of `path` succeeded when nothing was there.
fn removed(path: &Path, removal: io::Result<()>) -> Result<(), Error> {
    match removal {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(failed("remove", path)(error)),
        _ => Ok(()),
    }
}

fn hash(path: &Path) -> Result<String, Error> {
    File::open(path)
        .and_then(hash_reader)
        .map_err(failed("read", path))
}

/// Visit `path`, and if it is a directory what [`walk`] does.
fn walk_from(
    path: &Path,
    visit: &mut dyn FnMut(&Path, &Metadata) -> Result<bool, Error>,
) -> Result<(), Error> {
    let metadata = fs::symlink_metadata(path).map_err(failed("read", path))?;
    visit(path, &metadata)?;
    if metadata.is_dir() {
        walk(path, visit)?;
    }
    Ok(())
}

/// Visit everything beneath `dir` in name order, each with the metadata
/// of the entry itself, not of what a link leads to.  `visit` returns
/// whether to go on into a directory; no link is followed.
fn walk(
    dir: &Path,
    visit: &mut dyn FnMut(&Path, &Metadata) -> Result<bool, Error>,
) -> Result<(), Error> {
    walk_with(dir, |path, _| fs::symlink_metadata(path), visit)
}

fn walk_with(
    dir: &Path,
    stat: fn(&Path, &fs::DirEntry) -> io::Result<Metadata>,
    visit: &mut dyn FnMut(&Path, &Metadata) -> Result<bool, Error>,
) -> Result<(), Error> {
    let mut entries = fs::read_dir(dir)
        .and_then(Iterator::collect::<io::Result<Vec<_>>>)
        .map_err(failed("read", dir))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let metadata = stat(&path, &entry).map_err(failed("read", &path))?;
        if visit(&path, &metadata)? && metadata.is_dir() {
            walk_with(&path, stat, visit)?;
        }
    }
    Ok(())
}

type Snapshot = BTreeMap<PathBuf, (Option<String>, SystemTime)>;

/// The previous contents and times are evidence for restoring times
/// only if this digest matches the one we published. File names are
/// NUL-free, file digests are nonempty hex, and published times are
/// at least the start of their generating run, after the Unix epoch.
fn identity(files: &Snapshot) -> String {
    let mut key = Sha256::new();
    for (path, (digest, time)) in files {
        add(&mut key, path.as_os_str().as_encoded_bytes());
        add(&mut key, digest.as_deref().unwrap_or_default());
        let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
        add(&mut key, since.as_nanos().to_string());
    }
    hex_digest(&key.finalize())
}

/// The files of `out` before a run empties it, for [`restore`].
/// Missing data can only lose a chance to save work.
fn snapshot(out: &Path) -> Snapshot {
    let mut files = BTreeMap::new();
    if fs::symlink_metadata(out).is_ok_and(|metadata| metadata.is_dir()) {
        let _ = walk(out, &mut |path, metadata| {
            if metadata.is_file()
                && let Ok(modified) = metadata.modified()
            {
                files.insert(path.to_owned(), (hash(path).ok(), modified));
            }
            Ok(true)
        });
    }
    files
}

verus! {

/// Restore the old time only on a positive digest match. That time
/// remains a lower bound even when the attempt to restore it fails.
fn minimum_time<T: Copy, F: Fn(T)>(
    previous: Option<(&[u8], T)>, current: Option<&[u8]>, started: T, restore: F,
) -> (time: T)
    requires previous is Some ==> restore.requires((previous.unwrap().1,)),
    ensures
        if previous is Some && current is Some && previous.unwrap().0@ == current.unwrap()@ {
            &&& time == previous.unwrap().1
            &&& restore.ensures((time,), ())
        } else {
            time == started
        },
{
    if let (Some((old, modified)), Some(new)) = (previous, current) {
        if old.len() == new.len() && old.starts_with(new) {
            assert(old@ =~= new@);
            restore(modified);
            return modified;
        }
        proof {
            if old@ == new@ {
                assert forall|i: int| 0 <= i < new.len() implies #[trigger] old@[i] == new@[i] by {}
            }
        };
    }
    started
}

/// Only advance a time known to be earlier. Writing blindly on a read
/// error could backdate another hard link. The clock comparison and
/// filesystem effects come from the caller.
fn refresh<T, E, F: Fn(T) -> Result<(), E>>(
    earlier: Result<bool, E>, minimum: T, set: F,
) -> (result: Result<(), E>)
    requires set.requires((minimum,)),
    ensures match earlier {
        Ok(true) => set.ensures((minimum,), result),
        Ok(false) => result is Ok,
        Err(error) => result == Err(error),
    },
{
    match earlier {
        Ok(true) => set(minimum),
        Ok(false) => Ok(()),
        Err(error) => Err(error),
    }
}

/// A filesystem can round even a successful timestamp update down.
fn recorded<T>(time: T, earlier: bool) -> (valid: Option<T>)
    ensures valid == if earlier { None } else { Some(time) },
{
    if earlier { None } else { Some(time) }
}

} // verus!

/// Assuming collision-free file digests and a filesystem clock that
/// distinguishes this run from older builds, a changed output must
/// be newer than its previous consumers before we publish the stamp.
fn restore(out: &Path, before: &Snapshot, started: SystemTime) -> Result<String, Error> {
    let mut files = Snapshot::new();
    walk(out, &mut |path, metadata| {
        if metadata.is_file() {
            let previous = before
                .get(path)
                .and_then(|(sum, time)| sum.as_ref().map(|digest| (digest.as_bytes(), *time)));
            let current = hash(path).ok();
            let minimum = minimum_time(
                previous,
                current.as_ref().map(String::as_bytes),
                started,
                |time| {
                    let _ = fs::set_times_nofollow(path, FileTimes::new().set_modified(time));
                },
            );
            files.insert(path.to_owned(), (current, minimum));
        }
        Ok(true)
    })?;
    // Windows permits hard links. Restoring one name can backdate
    // another, even when both contents match. A previous check may
    // have updated a header without rebuilding its objects. From
    // here on only increase times, preserving every name's bound.
    for (path, (_, minimum)) in &files {
        ensure_time(path, *minimum).map_err(failed("set the modification time of", path))?;
    }
    // Read back after the last possible change through another name.
    for (path, (_, minimum)) in &mut files {
        let time = fs::symlink_metadata(path)
            .and_then(|m| m.modified())
            .map_err(failed("read the modification time of", path))?;
        *minimum = check_time(path, time, *minimum)?;
    }
    #[cfg(windows)]
    synchronize_links(out, &files)?;
    Ok(identity(&files))
}

fn check_time(path: &Path, time: SystemTime, minimum: SystemTime) -> Result<SystemTime, Error> {
    recorded(time, time < minimum).ok_or_else(|| {
        failed("keep the modification time of", path)(io::Error::other(
            "the filesystem stored an earlier time",
        ))
    })
}

fn ensure_time(path: &Path, minimum: SystemTime) -> io::Result<()> {
    let modified = fs::symlink_metadata(path).and_then(|m| m.modified());
    advance(path, modified, minimum)
}

fn advance(path: &Path, modified: io::Result<SystemTime>, minimum: SystemTime) -> io::Result<()> {
    refresh(modified.map(|time| time < minimum), minimum, |time| {
        fs::set_times_nofollow(path, FileTimes::new().set_modified(time))
    })
}

// Ninja caches times from directory listings on Windows. On NTFS,
// setting a time through one hard link can leave another entry stale
// even when a handle opened through either name sees the new time.
// Each name can safely write back the shared time we just verified.
#[cfg(any(windows, test))]
fn synchronize_links(out: &Path, files: &Snapshot) -> Result<(), Error> {
    let listed = |_: &Path, entry: &fs::DirEntry| entry.metadata();
    walk_with(out, listed, &mut |path, metadata| {
        if let Some((_, time)) = files.get(path) {
            advance(path, metadata.modified(), *time)
                .map_err(failed("set the modification time of", path))?;
        }
        Ok(true)
    })?;
    walk_with(out, listed, &mut |path, metadata| {
        if let Some((_, time)) = files.get(path) {
            let seen = metadata
                .modified()
                .map_err(failed("read the modification time of", path))?;
            check_time(path, seen, *time)?;
        }
        Ok(true)
    })
}

/// Refuse a directory the script wrote when it is, or holds, anything
/// but files and directories of the script's own.  Cabin reads what is
/// here, and compiles it, with the user's access, not the script's.
///
/// This holds for as long as nothing of the script still runs, which
/// `cabin-sandbox` sees to but for a process that left the script's
/// process group on macOS.
fn scan(dir: &Path) -> Result<(), Error> {
    let mut own = |path: &Path, metadata: &Metadata| {
        #[cfg(unix)]
        let linked = {
            use std::os::unix::fs::MetadataExt as _;
            metadata.is_file() && metadata.nlink() > 1
        };
        // A reparse point of any kind.  A second name is not looked
        // for: Windows lets a confined program link only to a file it
        // may write.
        #[cfg(windows)]
        let linked = {
            use std::os::windows::fs::MetadataExt as _;
            metadata.file_attributes() & 0x400 != 0
        };
        if (metadata.is_dir() || metadata.is_file()) && !linked {
            Ok(true)
        } else {
            Err(Error::Link(path.to_owned()))
        }
    };
    own(
        dir,
        &fs::symlink_metadata(dir).map_err(failed("read", dir))?,
    )?;
    walk(dir, &mut own)
}

/// Refuse an entry beneath `dirs` whose name is a precompiled header's.
/// No link is followed.
fn refuse_precompiled_headers(dirs: &[PathBuf]) -> Result<(), Error> {
    let mut refuse = |path: &Path, _: &Metadata| {
        // The lossy form keeps the ASCII suffix the rule looks at.
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if cabin_fs::path::is_precompiled_header_name(&name) {
            return Err(Error::PrecompiledHeader(path.to_owned()));
        }
        Ok(true)
    };
    // A directory the script removed, or put something else in place
    // of, holds nothing of its own.
    for dir in dirs {
        if fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_dir()) {
            walk(dir, &mut refuse)?;
        }
    }
    Ok(())
}

/// The end of what the script wrote to `stderr`, escaped for the
/// terminal.
fn tail(stderr: &Path) -> String {
    let mut end = Vec::new();
    let _ = File::open(stderr).and_then(|mut file| {
        let len = file.metadata()?.len();
        file.seek(SeekFrom::Start(len.saturating_sub(4096)))?;
        file.read_to_end(&mut end)
    });
    escape_control_chars_keeping_lines(String::from_utf8_lossy(&end).trim_end())
}
