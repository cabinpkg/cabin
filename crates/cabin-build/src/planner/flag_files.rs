//! The files that the flags of an action name, as the planner finds them.
//!
//! Proven are which names flags give ([`names_in`]), that an action waits
//! for the file of a name, if its path is UTF-8, and for the stamp of the
//! name ([`waited_for`]), that its edge has what it waits for as inputs
//! ([`cabin_driver::lower()`]), for which stamps `cabin-ninja` finds an
//! action that waits (`read_files`), and when a stamp has the time and size
//! of a file ([`needs_state`]).  Not proven is what connects them, such as
//! that [`FlagFiles::of`] looks up every name, because
//! `cabin_fs::resolve_dot_dots`, `cabin_fs::canonicalize_or_input`,
//! `Path::metadata`, `Path::starts_with`, `Path::strip_prefix`,
//! [`Checksum::of_bytes`] and `Debug` have no specification.  This assumes
//! that two names in a plan differ in 16 digits of their digests, and that
//! `Debug` tells two results of a lookup apart.  The tests of the planner
//! that read `flag_stamps` and those of `cabin` in `cli/flag_files.rs`
//! cover it.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cabin_core::Checksum;
use cabin_driver::Dialect;
#[cfg(verus_only)]
use cabin_driver::{
    flag_files::{READ, WRITTEN, all_passed, named},
    lower::words,
};
use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;

use crate::layout::{BUILD_SCRIPT_DIR, EMPTY_HEADER, flag_stamp, packages_dir};

pub(super) struct FlagFiles<'a> {
    dialect: Dialect,
    /// The directory the tools run in, where a relative name starts.
    profile_dir: &'a Utf8Path,
    /// The same without links.
    resolved_dir: PathBuf,
    /// By name, what an action waits for.  Most actions share their flags.
    found: HashMap<String, Vec<Utf8PathBuf>>,
    /// [`crate::BuildGraph::flag_stamps`].
    pub(super) stamps: BTreeMap<Utf8PathBuf, String>,
}

impl<'a> FlagFiles<'a> {
    pub(super) fn new(dialect: Dialect, profile_dir: &'a Utf8Path) -> Self {
        Self {
            dialect,
            profile_dir,
            resolved_dir: cabin_fs::canonicalize_or_input(profile_dir),
            found: HashMap::new(),
            stamps: BTreeMap::new(),
        }
    }

    /// For each name that the flags give, the file there and the stamp of
    /// the name.  Equal flags have equal files, as `plan::lemma_finished`
    /// assumes.
    ///
    /// A list of names has no stamp of its own.  Ninja compares commands,
    /// and `include-dirs = ["inc"]` gives the same command as a flag that
    /// names `inc`, so the stamp of one list would not tell what a build
    /// with the other list found.
    pub(super) fn of(&mut self, flags: &[String], more_flags: &[String]) -> Vec<Utf8PathBuf> {
        names_in(self.dialect, flags, more_flags)
            .into_iter()
            .flat_map(|name| self.look_up(name))
            .collect()
    }

    fn look_up(&mut self, name: String) -> Vec<Utf8PathBuf> {
        if let Some(files) = self.found.get(&name) {
            return files.clone();
        }
        // On Unix without `..`, which Ninja would drop without looking at the
        // file system.  The profile directory may not exist yet.
        let path = cabin_fs::resolve_dot_dots(self.profile_dir.join(&name).as_std_path()).ok();
        let file = path.as_deref().and_then(|path| self.file(path));
        // Ninja reads no other path.
        let utf8 = path.as_deref().and_then(Path::to_str);
        let input = file.as_ref().and(utf8).map(Utf8PathBuf::from);
        let stamp = flag_stamp(self.profile_dir, &Checksum::of_bytes(name.as_bytes()));
        let files = waited_for(input, stamp.clone());
        let text = format!("{:#?}\n", (&name, &path, &file));
        self.stamps.insert(stamp, text);
        self.found.insert(name, files.clone());
        files
    }

    fn file(&self, path: &Path) -> Option<File> {
        let metadata = path.metadata().ok().filter(std::fs::Metadata::is_file)?;
        let target = cabin_fs::canonicalize_or_input(path);
        // This goes by the place, since the plan of a narrower selection may
        // not build the file.
        let in_packages = [false, true]
            .map(|context| target.starts_with(packages_dir(&self.resolved_dir, context)));
        let of_script = target
            .strip_prefix(&self.resolved_dir)
            .is_ok_and(|inside| inside.iter().any(|name| name == BUILD_SCRIPT_DIR));
        let state = needs_state(path.to_str().is_some(), in_packages, of_script)
            .then(|| (metadata.modified().ok(), metadata.len()));
        Some(File { target, state })
    }
}

verus! {

/// The names that have a stamp: all that the flags give but Cabin's own
/// empty header, whether there is such a file or not.
fn names_in(dialect: Dialect, flags: &[String], more_flags: &[String]) -> (names: Vec<String>)
    ensures
        words(names@) == (named(dialect, all_passed(words(flags@)), READ@, WRITTEN@) + named(
            dialect,
            all_passed(words(more_flags@)),
            READ@,
            WRITTEN@,
        )).filter(|name: Seq<char>| name != EMPTY_HEADER@),
{
    let ghost others = |name: Seq<char>| name != EMPTY_HEADER@;
    let mut given = cabin_driver::flag_files(dialect, flags);
    let ghost first = given@;
    let mut more = cabin_driver::flag_files(dialect, more_flags);
    assert(words(first + more@) =~= words(first) + words(more@));
    given.append(&mut more);
    let mut names = Vec::new();
    let ghost all = given@;
    for name in iter: given
        invariant
            iter.seq() == all,
            others == (|name: Seq<char>| name != EMPTY_HEADER@),
            words(names@) == words(all.take(iter.index())).filter(others),
    {
        let ghost (before, text, next) = (names@, name@, words(all.take(iter.index() + 1)));
        assert(next.drop_last() =~= words(all.take(iter.index())));
        assert(next.last() == text);
        assert(words(before.push(name)) =~= words(before).push(text));
        proof {
            reveal(Seq::filter);
        }
        if name.as_str() != EMPTY_HEADER {
            names.push(name);
        }
    }
    assert(all.take(all.len() as int) =~= all);
    names
}

/// Whether a stamp has the time and size of a file.  Without them a change
/// can go unseen, unless Ninja has the file as an `input` and a target
/// builds it, so that it is newer after each change.  With them the plan
/// after such a change would call for a second run.
///
/// Targets are built `in_packages`, in either context.  What lies there `of`
/// a build `script` can get an older time from the script, which has run
/// when the last plan is made.  Objects of the sources that a script
/// generates count as its files, at the cost of that second run.
fn needs_state(input: bool, in_packages: [bool; 2], of_script: bool) -> (needed: bool)
    ensures
        !needed <==> input && (in_packages@[0] || in_packages@[1]) && !of_script,
{
    !(input && (in_packages[0] || in_packages[1]) && !of_script)
}

/// What an action waits for whose flags give a name: the `file` there, if
/// there is one, and the `stamp` of the name.
fn waited_for(file: Option<Utf8PathBuf>, stamp: Utf8PathBuf) -> (files: Vec<Utf8PathBuf>)
    ensures
        files@ == match file {
            Some(file) => seq![file, stamp],
            None => seq![stamp],
        },
{
    let mut files = Vec::new();
    if let Some(file) = file {
        files.push(file);
    }
    files.push(stamp);
    files
}

} // verus!

/// What tells a file from another one under the same path.
#[derive(Debug)]
#[expect(dead_code, reason = "`Debug` reads the fields")]
struct File {
    /// Where links in the path lead.
    target: PathBuf,
    /// The modification time and the size, if the stamp [`needs_state`].
    state: Option<(Option<SystemTime>, u64)>,
}
