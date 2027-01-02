//! The files that the flags of an action name, as the planner finds them.
//!
//! Proven are:
//!
//! - which names flags give ([`names_in`]);
//! - that an action waits for the found files that Ninja can name, those with
//!   a UTF-8 path, and for the stamp of a name or a search also when there are
//!   none ([`waited_for`]);
//! - when a link has a search ([`searches`]);
//! - that the edge of an action has what it waits for as inputs
//!   ([`cabin_driver::lower()`]);
//! - for which stamps `cabin-ninja` finds an action that waits (`read_files`);
//! - when a stamp has the time and size of a file ([`needs_state`]);
//! - in which directories a linker may look for its files
//!   ([`cabin_driver::search_dirs`]).
//!
//! Not proven is what connects them, such as that [`FlagFiles::of`] looks up
//! every name, and that [`FlagFiles::of_link`] looks up each one, without the
//! separators at its start, joined to every directory, and leaves out only the
//! files without a state.  The reason is that these have no specification:
//! `cabin_fs::resolve_dot_dots`, `cabin_fs::canonicalize_or_input`,
//! `str::trim_start_matches`, `Path::join`, `Path::metadata`, `Path::to_str`,
//! `Path::starts_with`, `Path::strip_prefix`, [`Checksum::of_bytes`] and
//! `Debug`.  This part assumes that the names and the commands of links in a
//! plan differ in 16 digits of their digests, and that `Debug` tells two
//! results of a lookup and two commands apart.  The tests of the planner that
//! read `flag_stamps` and those of `cabin` in `cli/flag_files.rs` cover it.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cabin_core::Checksum;
use cabin_driver::{BuildAction, Dialect, LinkAction};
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
    /// By directories and names.
    searched: HashMap<(Vec<String>, Vec<String>), Searched>,
    /// [`crate::BuildGraph::flag_stamps`].
    pub(super) stamps: BTreeMap<Utf8PathBuf, String>,
}

/// The files that a linker may take, and what a stamp says of them.
type Searched = (Vec<Utf8PathBuf>, String);

impl<'a> FlagFiles<'a> {
    pub(super) fn new(dialect: Dialect, profile_dir: &'a Utf8Path) -> Self {
        Self {
            dialect,
            profile_dir,
            resolved_dir: cabin_fs::canonicalize_or_input(profile_dir),
            found: HashMap::new(),
            searched: HashMap::new(),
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

    /// [`Self::of`] the flags of `link`, then the files that it may find in the
    /// directories that they name, and one stamp that says which.
    ///
    /// That stamp is of the command, for the reason that [`Self::of`] gives: a
    /// flag can name an archive that is an input in another manifest.  Ninja
    /// links again anyway if the last link that succeeded had another command.
    /// An earlier plan, before a build script reported its flags, can have
    /// another command for the same output, so a stamp of the output would
    /// change back and forth and repeat the link in every build.
    pub(super) fn of_link(&mut self, link: &LinkAction) -> Vec<Utf8PathBuf> {
        let dirs = cabin_driver::search_dirs(self.dialect, &link.arguments);
        let names = names_in(self.dialect, &link.arguments, &[]);
        let found = names.iter().flat_map(|name| self.look_up(name.clone()));
        let mut waited: Vec<_> = found.collect();
        if !searches(&dirs, &names) {
            return waited;
        }
        let lists = (dirs, names);
        let (files, found) = if let Some(result) = self.searched.get(&lists) {
            result.clone()
        } else {
            let result = self.search(&lists.0, &lists.1);
            self.searched.insert(lists, result.clone());
            result
        };
        let action = BuildAction::Link(link.clone());
        let command = cabin_driver::lower(self.dialect, &action).map(|edge| edge.command);
        let command = format!("{:?}", ("search", command));
        let stamp = flag_stamp(self.profile_dir, &Checksum::of_bytes(command.as_bytes()));
        self.stamps
            .insert(stamp.clone(), format!("{}\n{found}\n", link.output));
        waited.extend(waited_for(files, stamp));
        waited
    }

    /// Looks for `names` in `dirs`.  A change of a file found that the linker
    /// does not read runs the link again without need.  A file that a target
    /// builds counts only where [`needs_state`] says so, because the link
    /// itself could write it and a fresh build lacks it.
    fn search(&self, dirs: &[String], names: &[String]) -> Searched {
        let (mut files, mut found) = (Vec::new(), Vec::new());
        for dir in dirs {
            let Some(place) = self.resolve(dir) else {
                continue;
            };
            for name in names {
                // A name that starts with a separator is joined to `place`
                // too, without it.
                let path = place.join(name.trim_start_matches(std::path::is_separator));
                let path = cabin_fs::resolve_dot_dots(&path).ok();
                let file = path.as_deref().and_then(|path| self.file(path));
                if file.as_ref().is_some_and(|file| file.state.is_some()) {
                    files.extend(path.clone().and_then(|path| path.try_into().ok()));
                    found.push((dir, name, path, file));
                }
            }
        }
        (files, format!("{found:#?}"))
    }

    /// Where `name` leads, on Unix without `..`, which Ninja would drop without
    /// looking at the file system.  The profile directory may not exist yet.
    fn resolve(&self, name: &str) -> Option<PathBuf> {
        cabin_fs::resolve_dot_dots(self.profile_dir.join(name).as_std_path()).ok()
    }

    fn look_up(&mut self, name: String) -> Vec<Utf8PathBuf> {
        if let Some(files) = self.found.get(&name) {
            return files.clone();
        }
        let path = self.resolve(&name);
        let file = path.as_deref().and_then(|path| self.file(path));
        // Ninja reads no other path.
        let utf8 = path.as_deref().and_then(Path::to_str);
        let input = file.as_ref().and(utf8).map(Utf8PathBuf::from);
        let stamp = flag_stamp(self.profile_dir, &Checksum::of_bytes(name.as_bytes()));
        let files = waited_for(input.into_iter().collect(), stamp.clone());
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
/// `in_packages` says for each context whether the file lies where targets
/// are built, and `of_script` whether it lies below a [`BUILD_SCRIPT_DIR`],
/// as the files of a build script do.  Such a file can get an older time from
/// the script, which has run when the last plan is made.  Objects below that
/// directory, as those of the sources that a script generates, count as well,
/// at the cost of that second run.
fn needs_state(input: bool, in_packages: [bool; 2], of_script: bool) -> (needed: bool)
    ensures
        !needed <==> input && (in_packages@[0] || in_packages@[1]) && !of_script,
{
    !(input && (in_packages[0] || in_packages[1]) && !of_script)
}

/// Whether a linker has `names` to look for in `dirs`.  Then it has a stamp,
/// whatever it finds.
fn searches(dirs: &[String], names: &[String]) -> (searches: bool)
    ensures
        searches == (dirs@.len() > 0 && names@.len() > 0),
{
    !dirs.is_empty() && !names.is_empty()
}

/// What an action waits for: the `files` that a name or a search finds, and
/// the `stamp` of it also when there are none, since one can come.
fn waited_for(files: Vec<Utf8PathBuf>, stamp: Utf8PathBuf) -> (waited: Vec<Utf8PathBuf>)
    ensures
        waited@ == files@.push(stamp),
{
    let mut waited = files;
    waited.push(stamp);
    waited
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
