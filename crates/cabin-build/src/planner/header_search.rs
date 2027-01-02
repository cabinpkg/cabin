//! The headers that a compile finds in more than one place.
//!
//! A compiler reports the headers that it read, but not where it looked for
//! them before.  Ninja cannot tell that a new header comes first now, so the
//! compiles wait for a stamp that says which names have a choice.
//!
//! Proven are:
//!
//! - the directories that a compile searches ([`searched`]);
//! - the file whose directory a quoted include starts in ([`start_file`]), and
//!   that this directory comes first ([`own_first`]);
//! - that of equal real paths only the first counts ([`extend_new`]) or is
//!   entered ([`Held::add`]);
//! - which names are [`hidden`], which one makes a directory a build directory
//!   ([`is_owner`]), and which entries count there ([`counts`]);
//! - that of any two directories one is asked for its names, or, where only
//!   the names of the first directory count, of any two that include the
//!   first ([`asked`]);
//! - below which names the walk goes on ([`enters`]);
//! - what a stamp says of a header by the places found ([`choice`]), and that
//!   it says something else once the places of a header that a compile read
//!   change, unless the header is no standard one and had no place, or had
//!   one and now has another or none ([`lemma_another_place`],
//!   [`lemma_another_place_beside`]).
//!
//! Not proven is what gives these their input:
//!
//! - that a real path is the same for each spelling;
//! - that the walk finds each place in a list of directories, except for names
//!   without a choice, and enters each list once;
//! - that the stamp of a source has the names that its own directory has;
//! - that all compiles with include directories wait for a stamp.
//!
//! The reason is that these have no specification: `read_dir`, `metadata`,
//! `cabin_fs::canonicalize`, `cabin_fs::resolve_dot_dots`, `Path::components`,
//! `HashMap` over paths and names, `str::to_lowercase`, which
//! [`standard_header_for`] needs, [`Checksum::of_bytes`] and `Debug`.  This
//! part assumes that no two searches of a plan share 16 digits of their
//! digests, and that `Debug` tells what two of them found apart.  The tests of
//! the planner that read `flag_stamps` and those of `cabin` in
//! `cli/header_search.rs` cover it.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Debug;
use std::rc::Rc;

use cabin_core::Checksum;
#[cfg(verus_only)]
use cabin_driver::same_path;
use cabin_driver::{CompileAction, CompileArguments, CompileMode};
use camino::{Utf8Path, Utf8PathBuf};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

use super::settings::extend_new;
#[cfg(verus_only)]
use super::settings::listed;
use super::shadowing::standard_header_for;
use crate::layout::flag_stamp;
use crate::owner::OWNER_FILENAME;

/// Remembers what it asked the file system.  It lives while the compiles of
/// one graph get their stamps, and no directory changes meanwhile.
pub(super) struct HeaderSearch<'a> {
    profile_dir: &'a Utf8Path,
    /// The [`real`] path of each directory, which many targets can search.  By
    /// its text, because `C:` and `c:` are equal in paths.
    reals: HashMap<String, Utf8PathBuf>,
    /// The names in a directory, and of each directory there the real path.
    listed: HashMap<Utf8PathBuf, Rc<Listing>>,
    /// By include directories, which most compiles of a target share.
    searches: HashMap<Vec<Utf8PathBuf>, Rc<Search>>,
    /// By the stamp of the include directories and the directory of a source.
    beside: HashMap<(Utf8PathBuf, Utf8PathBuf), Utf8PathBuf>,
}

/// Directories by their real paths, so none is there twice.
struct Search {
    dirs: Vec<Utf8PathBuf>,
    stamp: Utf8PathBuf,
}

/// What a directory has.
#[derive(Default)]
struct Listing {
    /// By name, its real path if it is a directory.
    names: HashMap<String, Option<Utf8PathBuf>>,
    /// The names that a standard header has too.
    standard: Vec<String>,
}

#[derive(Debug, Default)]
struct Choices {
    places: BTreeMap<Utf8PathBuf, Vec<usize>>,
    /// Paths to the same directories as another path, through links.
    same: BTreeMap<Utf8PathBuf, Utf8PathBuf>,
    /// [`Held::links`].  What lies there has no new place, but another path,
    /// and `#include_next` goes on from where the path starts.
    links: BTreeMap<Utf8PathBuf, Vec<(usize, usize)>>,
}

impl<'a> HeaderSearch<'a> {
    pub(super) fn new(profile_dir: &'a Utf8Path) -> Self {
        Self {
            profile_dir,
            reals: HashMap::new(),
            listed: HashMap::new(),
            searches: HashMap::new(),
            beside: HashMap::new(),
        }
    }

    /// The stamps that `compile` waits for, whose texts go into `stamps`:
    /// one of its include directories, and one of what the directory of its
    /// source, where a quoted include starts, has in common with them.
    pub(super) fn of(
        &mut self,
        compile: &CompileAction,
        stamps: &mut BTreeMap<Utf8PathBuf, String>,
    ) -> Vec<Utf8PathBuf> {
        let Some(given) = searched(&compile.arguments) else {
            return Vec::new();
        };
        let given = given.iter().map(|dir| plain(&self.profile_dir.join(dir)));
        let given: Vec<Utf8PathBuf> = given.collect();
        let search = if let Some(search) = self.searches.get(&given) {
            search.clone()
        } else {
            let search = Rc::new(self.search(&given, stamps));
            self.searches.insert(given, search.clone());
            search
        };
        let mut waited = vec![search.stamp.clone()];
        let start = start_file(compile).map(|file| self.profile_dir.join(file));
        if let Some(own) = start.as_deref().and_then(Utf8Path::parent) {
            waited.push(self.beside(plain(own), &search, stamps));
        }
        waited
    }

    fn search(
        &mut self,
        given: &[Utf8PathBuf],
        stamps: &mut BTreeMap<Utf8PathBuf, String>,
    ) -> Search {
        let places: Vec<_> = given.iter().map(|dir| self.real(dir)).collect();
        let mut dirs = Vec::new();
        extend_new(&mut dirs, places.clone(), &[]);
        let choices = self.choices(dirs.iter().cloned().enumerate().collect(), None);
        let stamp = self.stamp(&given, &(places, choices), stamps);
        Search { dirs, stamp }
    }

    fn beside(
        &mut self,
        own: Utf8PathBuf,
        search: &Search,
        stamps: &mut BTreeMap<Utf8PathBuf, String>,
    ) -> Utf8PathBuf {
        let key = (search.stamp.clone(), own);
        if let Some(stamp) = self.beside.get(&key) {
            return stamp.clone();
        }
        let own = self.real(&key.1);
        let dirs = own_first(own.clone(), search.dirs.clone());
        let place = dirs[0].0;
        let choices = self.choices(dirs, Some(place));
        // Without the directory, which `--build-dir` can spell in many ways:
        // a build with another spelling must find the same stamp.
        let of = (search.stamp.file_name(), &key.1);
        let stamp = self.stamp(&of, &(own, choices), stamps);
        self.beside.insert(key, stamp.clone());
        stamp
    }

    fn real(&mut self, dir: &Utf8Path) -> Utf8PathBuf {
        let known = self.reals.entry(dir.to_string());
        known.or_insert_with(|| real(dir)).clone()
    }

    /// Adds the stamp of a search.  Its name comes from what the search is
    /// `of`, and its text also says what was `found`.
    fn stamp(
        &self,
        of: &dyn Debug,
        found: &dyn Debug,
        stamps: &mut BTreeMap<Utf8PathBuf, String>,
    ) -> Utf8PathBuf {
        let of = format!("{of:#?}\n");
        let stamp = flag_stamp(self.profile_dir, &Checksum::of_bytes(of.as_bytes()));
        stamps.insert(stamp.clone(), format!("{of}{found:?}\n"));
        stamp
    }

    /// What has a choice in `dirs` and below them, or only what the first of
    /// them, the place `own`, has too.
    fn choices(&mut self, dirs: Vec<(usize, Utf8PathBuf)>, own: Option<usize>) -> Choices {
        let mut choices = Choices::default();
        let mut entered = HashMap::from([(dirs.clone(), Utf8PathBuf::new())]);
        // The shortest path to a directory comes first.
        let mut left = VecDeque::from([(Utf8PathBuf::new(), dirs)]);
        while let Some((inside, dirs)) = left.pop_front() {
            let top = inside.as_str().is_empty();
            let lists: Vec<_> = dirs.iter().map(|(_, dir)| self.list(dir)).collect();
            let mut below = BTreeMap::new();
            for (name, (held, standard)) in merged(&dirs, &lists, own.is_some()) {
                let Held { files, dirs, links } = held;
                if let Some(places) = choice(files, top, standard, own) {
                    choices.places.insert(inside.join(name), places);
                }
                if !links.is_empty() {
                    choices.links.insert(inside.join(name), links);
                }
                if enters(&dirs, own) {
                    below.insert(inside.join(name), dirs);
                }
            }
            for (path, dirs) in below {
                match entered.entry(dirs.clone()) {
                    Entry::Occupied(first) => {
                        choices.same.insert(path, first.get().clone());
                    }
                    Entry::Vacant(new) => {
                        new.insert(path.clone());
                        left.push_back((path, dirs));
                    }
                }
            }
        }
        choices
    }

    /// The entries of `dir`, without the [`hidden`] names and those that do
    /// not count ([`counts`]).
    fn list(&mut self, dir: &Utf8Path) -> Rc<Listing> {
        if let Some(entries) = self.listed.get(dir) {
            return entries.clone();
        }
        let (mut entries, mut builds) = (Listing::default(), false);
        for entry in dir.read_dir_utf8().into_iter().flatten().flatten() {
            let (name, path) = (entry.file_name(), entry.path());
            if hidden(name) {
                builds |= is_owner(name) && path.is_file();
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let dir = if kind.is_symlink() {
                match path.metadata() {
                    Ok(target) if target.is_dir() => {
                        // The walk ends because each directory has its real
                        // path or is a real one below those given.  By its
                        // own path, a link that leads back would be a new
                        // directory each time.
                        let real = cabin_fs::canonicalize(path).map(Utf8PathBuf::from_path_buf);
                        let Ok(Ok(real)) = real else {
                            continue;
                        };
                        Some(real)
                    }
                    Ok(_) => None,
                    Err(_) => continue,
                }
            } else {
                kind.is_dir().then(|| path.to_owned())
            };
            entries.names.insert(name.to_owned(), dir);
        }
        entries.names.retain(|_, dir| counts(builds, dir.is_some()));
        let names = entries.names.keys();
        entries.standard = names
            .filter(|name| standard_header_for(name).is_some())
            .cloned()
            .collect();
        let entries = Rc::new(entries);
        self.listed.insert(dir.to_owned(), entries.clone());
        entries
    }
}

/// Which of `dirs`, with their `lists`, have each name, or only each name of
/// the `first` of them, and whether a standard header has it.  A name without
/// a choice can be missing ([`asked`]).
fn merged<'a>(
    dirs: &[(usize, Utf8PathBuf)],
    lists: &'a [Rc<Listing>],
    first: bool,
) -> HashMap<&'a str, (Held, bool)> {
    let mut names = HashMap::<_, (Held, bool)>::new();
    let lengths: Vec<_> = lists.iter().map(|list| list.names.len()).collect();
    for (list, is_asked) in lists.iter().zip(asked(&lengths, first)) {
        if is_asked {
            names.extend(
                list.names
                    .keys()
                    .map(|name| (name.as_str(), <_>::default())),
            );
        }
        for name in &list.standard {
            names.entry(name).or_default().1 = true;
        }
    }
    if first {
        names.retain(|name, _| lists[0].names.contains_key(*name));
    }
    for ((place, _), list) in dirs.iter().zip(lists) {
        if list.names.len() < names.len() {
            for (name, dir) in &list.names {
                if let Some((held, _)) = names.get_mut(name.as_str()) {
                    held.add(*place, dir.clone());
                }
            }
        } else {
            for (name, (held, _)) in &mut names {
                if let Some(dir) = list.names.get(*name) {
                    held.add(*place, dir.clone());
                }
            }
        }
    }
    names
}

/// `dir` in one spelling: `first/.` is `first`.
fn plain(dir: &Utf8Path) -> Utf8PathBuf {
    dir.components().collect()
}

/// `dir` without links, if it is there.  A `..` can lead through the profile
/// directory, which may not exist yet.
fn real(dir: &Utf8Path) -> Utf8PathBuf {
    let real = cabin_fs::resolve_dot_dots(dir.as_std_path())
        .map_or_else(|_| dir.into(), cabin_fs::canonicalize_or_input);
    Utf8PathBuf::from_path_buf(real).unwrap_or_else(|_| dir.to_owned())
}

verus! {

/// Which lists, by their `lengths`, give the names to look up.  Of two with
/// the same name one is enough, so the longest gives none: many targets can
/// share its directory.  If only names of the `first` list count, it gives
/// them alone, unless all others together are shorter.
fn asked(lengths: &[usize], first: bool) -> (asked: Vec<bool>)
    ensures
        asked@.len() == lengths@.len(),
        forall|one: int, other: int|
            0 <= one < other < lengths@.len() && (first ==> one == 0) ==> asked@[one] || asked@[other],
{
    let (mut longest, mut others) = (0, 0usize);
    for index in 0..lengths.len()
        invariant
            lengths@.len() > 0 ==> longest < lengths@.len(),
    {
        if lengths[index] > lengths[longest] {
            longest = index;
        }
        if index > 0 {
            others = others.saturating_add(lengths[index]);
        }
    }
    let only_first = first && !lengths.is_empty() && lengths[0] <= others;
    let mut asked = Vec::new();
    for index in 0..lengths.len()
        invariant
            asked@.len() == index,
            forall|i: int| 0 <= i < index
                ==> #[trigger] asked@[i] == if only_first { i == 0 } else { i != longest },
    {
        asked.push(if only_first { index == 0 } else { index != longest });
    }
    asked
}

/// The file whose directory a quoted include of `compile` starts in.  GCC and
/// MSVC precompile a header through a source of Cabin's, and the source of a
/// `system` header unit is only a name.  No such compile has `modules`, and
/// one that has them starts where its scan does.
pub open spec fn started(compile: CompileAction) -> Option<Utf8PathBuf> {
    match compile.mode {
        CompileMode::Precompile(pch) if compile.modules is None => Some(pch.header),
        CompileMode::HeaderUnit { system: true, .. } if compile.modules is None => None,
        _ => Some(compile.source),
    }
}

/// The directories of a compile's own search, in the order in which it goes
/// through them.  Without one there is no choice to wait for.
fn searched(arguments: &CompileArguments) -> (dirs: Option<Vec<Utf8PathBuf>>)
    ensures
        match dirs {
            Some(dirs) => dirs@.len() > 0 && dirs@ == arguments.include_dirs@ + arguments.system_include_dirs@,
            None => arguments.include_dirs@.len() == 0 && arguments.system_include_dirs@.len() == 0,
        },
{
    let mut dirs = arguments.include_dirs.clone();
    dirs.extend_from_slice(&arguments.system_include_dirs);
    assert(dirs@ =~= arguments.include_dirs@ + arguments.system_include_dirs@);
    if dirs.is_empty() { None } else { Some(dirs) }
}

/// Whether a name is hidden, such as `.git` and `.DS_Store`.
fn hidden(name: &str) -> (hidden: bool)
    ensures hidden == (name.spec_bytes().len() > 0 && name.spec_bytes()[0] == b'.'),
{
    let bytes = name.as_bytes();
    !bytes.is_empty() && bytes[0] == b'.'
}

/// Whether the directory that has this name is a build directory.
fn is_owner(name: &str) -> (is_owner: bool)
    ensures is_owner == (name@ == OWNER_FILENAME@),
{
    name == OWNER_FILENAME
}

/// Of a build directory only the files count, which are the user's: what one
/// build makes in a subdirectory would call for compiles in another.
fn counts(in_build_dir: bool, is_dir: bool) -> (counts: bool)
    ensures counts == !(in_build_dir && is_dir),
{
    !(in_build_dir && is_dir)
}

fn start_file(compile: &CompileAction) -> (file: Option<&Utf8PathBuf>)
    ensures
        match file {
            Some(file) => started(*compile) == Some(*file),
            None => started(*compile) is None,
        },
{
    match &compile.mode {
        CompileMode::Precompile(pch) if compile.modules.is_none() => Some(&pch.header),
        CompileMode::HeaderUnit { system: true, .. } if compile.modules.is_none() => None,
        _ => Some(&compile.source),
    }
}

/// Which directories of a search have a name, those that come first before
/// the others.
#[derive(Default)]
struct Held {
    files: Vec<usize>,
    /// Where it is a directory, and the real path.
    dirs: Vec<(usize, Utf8PathBuf)>,
    /// Where it is a directory that an earlier place has, and that place.
    links: Vec<(usize, usize)>,
}

spec fn known(dirs: Seq<(usize, Utf8PathBuf)>, dir: Utf8PathBuf) -> bool {
    exists|i: int| 0 <= i < dirs.len() && same_path((#[trigger] dirs[i]).1, dir)
}

impl Held {
    /// The name is in the directory at `place` too, as a file or as the
    /// directory `dir`.
    fn add(&mut self, place: usize, dir: Option<Utf8PathBuf>)
        ensures
            match dir {
                None => *final(self) == (Held { files: final(self).files, ..*old(self) })
                    && final(self).files@ == old(self).files@.push(place),
                Some(dir) if known(old(self).dirs@, dir) => *final(self) == (Held {
                    links: final(self).links,
                    ..*old(self)
                }) && exists|i: int| 0 <= i < old(self).dirs@.len()
                    && same_path((#[trigger] old(self).dirs@[i]).1, dir)
                    && final(self).links@ == old(self).links@.push((place, old(self).dirs@[i].0)),
                Some(dir) => *final(self) == (Held { dirs: final(self).dirs, ..*old(self) })
                    && final(self).dirs@ == old(self).dirs@.push((place, dir)),
            },
    {
        let Some(real) = dir else {
            self.files.push(place);
            return;
        };
        for one in seen: &self.dirs
            invariant
                *self == *old(self),
                dir == Some(real),
                forall|i: int| 0 <= i < seen.index() ==> !same_path((#[trigger] self.dirs@[i]).1, real),
        {
            assert(*one == self.dirs@[seen.index() as int]);
            if one.1 == real {
                self.links.push((place, one.0));
                return;
            }
        }
        self.dirs.push((place, real));
    }
}

/// Each of `dirs` with its place in them, but none that is `own`.
spec fn others(dirs: Seq<Utf8PathBuf>, own: Utf8PathBuf) -> Seq<(usize, Utf8PathBuf)>
    decreases dirs.len(),
{
    if dirs.len() == 0 {
        Seq::empty()
    } else {
        let before = others(dirs.drop_last(), own);
        if same_path(dirs.last(), own) { before } else { before.push(((dirs.len() - 1) as usize, dirs.last())) }
    }
}

/// The search of a quoted include: `own`, the directory of the source, comes
/// before the include directories.  If it is one of them, it keeps the place.
fn own_first(own: Utf8PathBuf, dirs: Vec<Utf8PathBuf>) -> (search: Vec<(usize, Utf8PathBuf)>)
    ensures
        search@.len() > 0,
        search@[0].1 == own,
        search@.skip(1) == others(dirs@, own),
        search@[0].0 < dirs@.len() ==> same_path(dirs@[search@[0].0 as int], own),
        search@[0].0 >= dirs@.len() ==> search@[0].0 == dirs@.len() && !listed(dirs@, own),
{
    let ghost all = dirs@;
    let mut place = dirs.len();
    let mut rest = Vec::new();
    for (next, dir) in seen: dirs.into_iter().enumerate()
        invariant
            seen.seq().len() == all.len() <= usize::MAX,
            forall|i: int| 0 <= i < all.len() ==> #[trigger] seen.seq()[i] == (i as usize, all[i]),
            rest@ == others(all.take(seen.index() as int), own),
            place < all.len() ==> same_path(all[place as int], own),
            place >= all.len() ==> place == all.len() && forall|i: int|
                0 <= i < seen.index() ==> !same_path(#[trigger] all[i], own),
    {
        proof {
            let until = all.take(next + 1);
            assert(until.drop_last() =~= all.take(next as int));
            assert(until.last() == dir);
        }
        if dir == own {
            place = next;
        } else {
            rest.push((next, dir));
        }
    }
    assert(all.take(all.len() as int) =~= all);
    let mut search = vec![(place, own)];
    search.append(&mut rest);
    assert(search@.skip(1) =~= others(all, own));
    search
}

/// Whether a header can have a choice below one name, which leads to `dirs`:
/// if they are two or more, and for a source if the first is in its `own`
/// directory.
fn enters(dirs: &[(usize, Utf8PathBuf)], own: Option<usize>) -> (enters: bool)
    ensures
        enters == (dirs@.len() > 1 && (own matches Some(own) ==> dirs@[0].0 == own)),
{
    dirs.len() > 1 && match own {
        Some(own) => dirs[0].0 == own,
        None => true,
    }
}

/// The `places` of a header in a search, if a new or a missing one can make
/// it another file.  The toolchain is one more place of a `standard` header.
/// For a source only what its `own` directory has counts: the other choices
/// are those of its include directories.
spec fn chosen(places: Seq<usize>, standard: bool, own: Option<usize>) -> Option<Seq<usize>> {
    if (places.len() > 1 || places.len() == 1 && standard) && (own matches Some(own) ==> places[0] == own) {
        Some(places)
    } else {
        None
    }
}

/// What a stamp says of a name that lies directly in the directories of a
/// search, at the `top`, or below them.  Only there it can be the name of a
/// standard header.
fn choice(places: Vec<usize>, top: bool, standard_name: bool, own: Option<usize>) -> (choice: Option<Vec<usize>>)
    ensures
        match choice {
            Some(choice) => chosen(places@, top && standard_name, own) == Some(choice@),
            None => chosen(places@, top && standard_name, own) is None,
        },
{
    let standard = top && standard_name;
    let chosen = places.len() > 1 || places.len() == 1 && standard;
    let counts = match own {
        Some(own) => chosen && places[0] == own,
        None => chosen,
    };
    if counts { Some(places) } else { None }
}

/// A header that a compile read had a place `before`.  If it has others
/// `after`, the stamp says something else, unless the only place of a header
/// that is no standard one moved.  Then the path that the compile read is
/// gone, or something older has taken it.  Ninja is sure to see only the
/// first, and only if it recorded that path for the compile: it can have
/// recorded none, or the target of a link.
proof fn lemma_another_place(before: Seq<usize>, after: Seq<usize>, standard: bool)
    requires
        before.len() > 0 || standard,
        before != after,
        before.len() == 1 && after.len() <= 1 ==> standard,
    ensures
        chosen(before, standard, None) != chosen(after, standard, None),
{
    assert(before.len() == 0 && after.len() == 0 ==> before =~= after);
}

/// The places of a header for a source: those `given`, in the include
/// directories, and before them its `own` directory if that `has` it.
spec fn with_own(own: usize, has: bool, given: Seq<usize>) -> Seq<usize> {
    if has { seq![own] + given } else { given }
}

/// The same for a source, whose `own` directory is no include directory: one
/// of the two stamps for which it waits says something else.  If it is one,
/// the stamp of the include directories has all places.
proof fn lemma_another_place_beside(
    own: usize, before: (bool, Seq<usize>), after: (bool, Seq<usize>), standard: bool,
)
    requires
        !before.1.contains(own),
        !after.1.contains(own),
        with_own(own, before.0, before.1).len() > 0 || standard,
        before != after,
        with_own(own, before.0, before.1).len() == 1 && with_own(own, after.0, after.1).len() <= 1 ==> standard,
    ensures
        chosen(with_own(own, before.0, before.1), standard, Some(own))
            != chosen(with_own(own, after.0, after.1), standard, Some(own))
        || chosen(before.1, standard, None) != chosen(after.1, standard, None),
{
    let (one, two) = (with_own(own, before.0, before.1), with_own(own, after.0, after.1));
    assert(before.0 ==> one.skip(1) =~= before.1);
    assert(after.0 ==> two.skip(1) =~= after.1);
    assert(!before.0 && before.1.len() > 0 ==> one[0] != own);
    assert(!after.0 && after.1.len() > 0 ==> two[0] != own);
    assert(before.1.len() == 0 && after.1.len() == 0 ==> before.1 =~= after.1);
}

} // verus!
