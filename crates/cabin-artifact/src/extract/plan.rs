//! What an extraction does with each entry of an archive.
//!
//! Verus proves that an [`Extraction`] gives each entry the answer of
//! [`Extraction::early`] or else of [`settled`], and that what it accepts is
//! consistent, stays below the destination and keeps the limits.  Every
//! archive format uses it; reading an archive and writing files stay with
//! the caller.

#[cfg(verus_only)]
use cabin_fs::path::{joined, views};
use vstd::prelude::*;

#[cfg(verus_only)]
use super::path::{Fate, fate, kept, lemma_destination, names_file, stays_below};
use super::path::{PathError, is_file_name, place};
#[cfg(verus_only)]
use super::tree::{Claim, consistent, described, folded, respells};
use super::tree::{ClaimError, TargetTree};
use super::{ExtractLimits, SafeExtractOptions};

verus! {

/// What an entry says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    File,
    Directory,
    Symlink,
    /// A hard link, a device and so on.
    Other,
}

/// Why an extraction stops.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    TooManyEntries,
    PathTooLong,
    Unsupported,
    Path(PathError),
    Claim(ClaimError),
    EntryTooLarge,
    ArchiveTooLarge,
    /// The archive says that a file is longer than it is.
    Truncated { declared: u64, written: u64 },
}

/// The kind of a zip entry, whose Unix mode is optional.  A mode without a
/// file type says nothing, and the name alone tells a directory from a file.
pub(super) open spec fn kind_of(mode: Option<u32>, is_dir: bool) -> Kind {
    match mode {
        Some(mode) if mode & 0o170_000 == 0o120_000 => Kind::Symlink,
        Some(mode) if mode & 0o170_000 != 0 && mode & 0o170_000 != 0o100_000 && mode & 0o170_000 != 0o040_000 => Kind::Other,
        _ => if is_dir { Kind::Directory } else { Kind::File },
    }
}

pub(super) fn zip_kind(mode: Option<u32>, is_dir: bool) -> (kind: Kind)
    ensures kind == kind_of(mode, is_dir),
{
    match mode {
        Some(mode) if mode & 0o170_000 == 0o120_000 => Kind::Symlink,
        Some(mode) if !matches!(mode & 0o170_000, 0 | 0o100_000 | 0o040_000) => Kind::Other,
        _ => if is_dir { Kind::Directory } else { Kind::File },
    }
}

/// Neither a file nor a directory, nor a symlink that is left out.
pub(super) open spec fn unsupported(kind: Kind, options: SafeExtractOptions<'_>) -> bool {
    kind is Other || kind is Symlink && !options.skip_symlinks
}

/// The name of a file reads like one.  With a prefix to strip it need not.
pub(super) open spec fn named_as(name: Seq<char>, kind: Kind, options: SafeExtractOptions<'_>) -> bool {
    kind is File && options.strip_prefix is None ==> names_file(name)
}

/// What happens to an entry with the destination `parts`: `tree` becomes
/// `after`.  `folds` are its collision folds if spellings are compared, and
/// `most` limits the directories.
pub(super) open spec fn settled(
    tree: TargetTree, after: TargetTree, most: usize, parts: Seq<Seq<char>>, kind: Kind, named: bool,
    folds: Option<Seq<Seq<char>>>, result: Result<Option<String>, Refusal>,
) -> bool {
    let dir = kind is Directory;
    &&& described(tree.claims(), tree.files(), tree.dirs())
    &&& if folds is Some && respells(tree.claims(), parts, folds->Some_0) {
        result == Ok::<_, Refusal>(None::<String>) && after == tree
    } else if tree.blocked(parts, dir) {
        result matches Err(Refusal::Claim(ClaimError::Conflict(path))) && tree.conflict(parts, dir, path@)
    } else if tree.taken(parts, dir) {
        result == Err::<Option<String>, _>(Refusal::Claim(ClaimError::Duplicate))
    } else {
        &&& after.claims() == tree.claims().push(Claim { parts, dir, folds })
        &&& described(after.claims(), after.files(), after.dirs())
        &&& if after.dirs().len() > most {
            result == Err::<Option<String>, _>(Refusal::Claim(ClaimError::TooManyDirectories))
        } else if kind is Symlink || kind is Other {
            result == Err::<Option<String>, _>(Refusal::Unsupported)
        } else if !named {
            result == Err::<Option<String>, _>(Refusal::Path(PathError::Unsafe))
        } else {
            result matches Ok(Some(path)) && path@ == joined(parts)
        }
    }
}

/// `started` begins an extraction.
pub(super) open spec fn begun(started: Extraction<'_>, options: SafeExtractOptions<'_>, limits: ExtractLimits) -> bool {
    &&& started.holds()
    &&& started.options() == options && started.limits() == limits
    &&& started.entries() == 0 && started.written() == 0 && started.names().len() == 0
    &&& started.tree().claims().len() == 0
}

/// [`Extraction::count`] goes from `before` to `after`.
pub(super) open spec fn counted(before: Extraction<'_>, after: Extraction<'_>, more: usize, result: Result<(), Refusal>) -> bool {
    &&& after.holds()
    &&& match result {
        Ok(()) => {
            &&& before.entries() + more <= before.limits().max_entries
            &&& after.entries() == before.entries() + more
        },
        Err(refusal) => refusal is TooManyEntries && before.entries() + more > before.limits().max_entries,
    }
    &&& after.options() == before.options() && after.limits() == before.limits()
    &&& after.written() == before.written() && after.tree() == before.tree()
    &&& after.names() == before.names()
}

/// [`Extraction::enter`] goes from `before` to `after`.
#[verifier::prophetic]
pub(super) open spec fn entered<F: Fn(&str) -> String>(
    before: Extraction<'_>, after: Extraction<'_>, name: Seq<char>, kind: Kind, typed_first: bool, fold: F,
    result: Result<Option<String>, Refusal>,
) -> bool {
    &&& after.same_counts(before)
    &&& result is Ok ==> after.holds() && after.names() == before.names().push(name)
    &&& match before.early(name, kind, typed_first) {
        Some(Err(refusal)) => result == Err::<Option<String>, _>(refusal),
        Some(Ok(())) => result == Ok::<_, Refusal>(None::<String>) && after.tree() == before.tree(),
        None => {
            let parts = fate(name, before.options().strip_prefix, before.options().skip_excluded_names)->At_0;
            exists|folds: Option<Seq<Seq<char>>>| {
                &&& #[trigger] settled(
                    before.tree(), after.tree(), before.limits().max_entries, parts, kind, named_as(name, kind, before.options()),
                    folds, result,
                )
                &&& folds is Some <==> before.compares(kind)
                &&& folds matches Some(folds) ==> folded(fold, parts, folds)
            }
        },
    }
}

/// [`Extraction::write`] goes from `before` to `after`.
pub(super) open spec fn charged(
    before: Extraction<'_>, after: Extraction<'_>, written: u64, declared: u64, result: Result<(), Refusal>,
) -> bool {
    &&& result == if written > before.limits().max_entry_bytes {
        Err(Refusal::EntryTooLarge)
    } else if before.written() + written > before.limits().max_total_bytes {
        Err(Refusal::ArchiveTooLarge)
    } else if written != declared {
        Err(Refusal::Truncated { declared, written })
    } else {
        Ok(())
    }
    &&& result is Ok ==> {
        &&& after.holds()
        &&& after.written() == before.written() + written
        &&& after.options() == before.options() && after.limits() == before.limits()
        &&& after.entries() == before.entries() && after.tree() == before.tree()
        &&& after.names() == before.names()
    }
}

/// What a zip of `compressed` bytes may write, in all, is a multiple of
/// that above a floor.
pub(super) open spec fn for_zip(limits: ExtractLimits, compressed: int) -> Option<ExtractLimits> {
    if compressed > limits.max_total_bytes {
        None
    } else {
        let scaled = vstd::math::max(limits.ratio * compressed, limits.ratio_floor_bytes as int);
        Some(ExtractLimits { max_total_bytes: vstd::math::min(scaled, limits.max_total_bytes as int) as u64, ..limits })
    }
}

/// The extraction of one archive.  A refusal ends it.
pub(super) struct Extraction<'a> {
    options: SafeExtractOptions<'a>,
    limits: ExtractLimits,
    entries: usize,
    /// The bytes written so far.
    written: u64,
    saw_prefix: bool,
    tree: TargetTree,
    /// The names of the entries that did not stop the extraction.
    names: Ghost<Seq<Seq<char>>>,
}

impl<'a> Extraction<'a> {
    /// Each function here keeps this unless it refuses.
    pub(super) closed spec fn holds(self) -> bool {
        &&& self.tree.holds() && self.tree.sourced(None)
        &&& self.tree.dirs().len() <= self.limits.max_entries && self.entries <= self.limits.max_entries
        &&& forall|i: int| 0 <= i < self.tree.claims().len() ==> stays_below(#[trigger] self.tree.claims()[i].parts)
        &&& self.written <= self.limits.max_total_bytes
        &&& self.options.strip_prefix is Some ==> (self.saw_prefix <==> exists|i: int|
            0 <= i < self.names@.len() && kept(#[trigger] self.names@[i]).len() > 0)
    }

    pub(super) closed spec fn options(self) -> SafeExtractOptions<'a> {
        self.options
    }

    pub(super) closed spec fn limits(self) -> ExtractLimits {
        self.limits
    }

    pub(super) closed spec fn entries(self) -> usize {
        self.entries
    }

    pub(super) closed spec fn written(self) -> u64 {
        self.written
    }

    pub(super) closed spec fn tree(self) -> TargetTree {
        self.tree
    }

    pub(super) closed spec fn names(self) -> Seq<Seq<char>> {
        self.names@
    }

    #[cfg(verus_only)]
    pub(super) proof fn lemma_described(self)
        requires self.holds(),
        ensures described(self.tree().claims(), self.tree().files(), self.tree().dirs()),
    {
        self.tree.lemma_consistent();
    }

    /// The parts of the state that an entry's own rules leave alone.
    pub(super) open spec fn same_counts(self, before: Self) -> bool {
        &&& self.options() == before.options() && self.limits() == before.limits()
        &&& self.entries() == before.entries() && self.written() == before.written()
    }

    pub(super) fn new(options: SafeExtractOptions<'a>, limits: ExtractLimits) -> (extraction: Self)
        ensures begun(extraction, options, limits),
    {
        Self {
            options,
            limits,
            entries: 0,
            written: 0,
            saw_prefix: false,
            tree: TargetTree::new(),
            names: Ghost(Seq::empty()),
        }
    }

    /// Counts `more` entries.
    pub(super) fn count(&mut self, more: usize) -> (result: Result<(), Refusal>)
        requires old(self).holds(),
        ensures counted(*old(self), *final(self), more, result),
    {
        if more > self.limits.max_entries - self.entries {
            return Err(Refusal::TooManyEntries);
        }
        self.entries += more;
        Ok(())
    }

    /// Whether the path rules, and `typed_first` the kind, stop an entry or
    /// leave it out before its destination matters.
    pub(super) open spec fn early(self, name: Seq<char>, kind: Kind, typed_first: bool) -> Option<Result<(), Refusal>> {
        let (options, limits) = (self.options(), self.limits());
        if vstd::utf8::encode_utf8(name).len() > limits.max_path_bytes {
            Some(Err(Refusal::PathTooLong))
        } else if typed_first && unsupported(kind, options) {
            Some(Err(Refusal::Unsupported))
        } else {
            match fate(name, options.strip_prefix, options.skip_excluded_names) {
                Fate::Refused(error) => Some(Err(Refusal::Path(error))),
                Fate::LeftOut => Some(Ok(())),
                Fate::At(_) => if kind is Symlink && options.skip_symlinks { Some(Ok(())) } else { None },
            }
        }
    }

    /// The destination of an entry, relative to that of the archive, or
    /// `None` if it is left out.  A zip entry has its kind checked before
    /// its path (`typed_first`), a tar entry after its destination.
    pub(super) fn enter<F: Fn(&str) -> String>(&mut self, name: &str, kind: Kind, typed_first: bool, fold: F)
        -> (result: Result<Option<String>, Refusal>)
        requires
            old(self).holds(),
            forall|part: &str| fold.requires((part,)),
        ensures entered(*old(self), *final(self), name@, kind, typed_first, fold, result),
    {
        let bytes = name.as_bytes();
        if bytes.len() > self.limits.max_path_bytes {
            return Err(Refusal::PathTooLong);
        }
        let unsupported = match kind {
            Kind::File | Kind::Directory => false,
            Kind::Symlink => !self.options.skip_symlinks,
            Kind::Other => true,
        };
        if typed_first && unsupported {
            return Err(Refusal::Unsupported);
        }
        let placed = place(name, self.options.strip_prefix, self.options.skip_excluded_names, &mut self.saw_prefix);
        let parts = match placed {
            Ok(parts) => parts,
            Err(error) => return Err(Refusal::Path(error)),
        };
        let ghost names = self.names@;
        self.names = Ghost(names.push(name@));
        proof {
            assert(self.names@.last() == name@);
            assert(forall|i: int| 0 <= i < names.len() ==> self.names@[i] == names[i]);
        }
        let Some(parts) = parts else {
            return Ok(None);
        };
        if matches!(kind, Kind::Symlink) && !unsupported {
            return Ok(None);
        }
        proof { lemma_destination(name@, self.options.strip_prefix, self.options.skip_excluded_names); }
        let ghost before = *self;
        let named = !matches!(kind, Kind::File) || self.options.strip_prefix.is_some() || is_file_name(name);
        let result = self.settle(&parts, kind, named, fold);
        proof {
            let options = old(self).options();
            assert(fate(name@, options.strip_prefix, options.skip_excluded_names)->At_0 == views(parts@));
            assert(before.tree() == old(self).tree() && before.limits() == old(self).limits());
            assert(before.compares(kind) == old(self).compares(kind));
            assert(named == named_as(name@, kind, options));
        }
        result
    }

    fn settle<F: Fn(&str) -> String>(&mut self, parts: &[String], kind: Kind, named: bool, fold: F)
        -> (result: Result<Option<String>, Refusal>)
        requires
            old(self).holds(),
            forall|part: &str| fold.requires((part,)),
            kind is Symlink ==> !old(self).options().skip_symlinks,
            stays_below(views(parts@)),
        ensures
            final(self).same_counts(*old(self)),
            final(self).names() == old(self).names(),
            result is Ok ==> final(self).holds(),
            exists|folds: Option<Seq<Seq<char>>>| {
                &&& #[trigger] settled(
                    old(self).tree(), final(self).tree(), old(self).limits().max_entries, views(parts@), kind, named, folds, result,
                )
                &&& folds is Some <==> old(self).compares(kind)
                &&& folds matches Some(folds) ==> folded(fold, views(parts@), folds)
            },
    {
        let dir = matches!(kind, Kind::Directory);
        let ghost tree = self.tree;
        let mut folds = Ghost(None);
        if self.options.skip_case_collisions && matches!(kind, Kind::File | Kind::Directory) {
            let respelled = self.tree.respelled(parts, fold);
            folds = Ghost(Some(respelled.1@));
            if respelled.0 {
                let result = Ok(None);
                proof { tree.lemma_consistent(); }
                assert(settled(old(self).tree(), self.tree(), old(self).limits().max_entries, views(parts@), kind, named, folds@, result));
                return result;
            }
        }
        proof {
            let (all, now) = (views(parts@), self.tree);
            assert forall|path: Seq<char>| #[trigger] now.conflict(all, dir, path) == tree.conflict(all, dir, path) by {}
            assert forall|path: Seq<char>| #[trigger] tree.conflict(all, dir, path) == now.conflict(all, dir, path) by {}
            assert(now.blocked(all, dir) == tree.blocked(all, dir));
        }
        let result = match self.tree.claim(parts, dir, folds, self.limits.max_entries) {
            Err(error) => Err(Refusal::Claim(error)),
            Ok(path) => match kind {
                Kind::Symlink | Kind::Other => Err(Refusal::Unsupported),
                Kind::File | Kind::Directory => if named { Ok(Some(path)) } else { Err(Refusal::Path(PathError::Unsafe)) },
            },
        };
        proof {
            tree.lemma_consistent();
            self.tree.lemma_consistent();
        }
        assert(settled(old(self).tree(), self.tree(), old(self).limits().max_entries, views(parts@), kind, named, folds@, result));
        result
    }

    pub(super) open spec fn compares(self, kind: Kind) -> bool {
        self.options().skip_case_collisions && (kind is File || kind is Directory)
    }

    /// How many bytes of a file to read at most: one more than it may have,
    /// so that a file that is too large shows.
    pub(super) fn read_limit(&self) -> (most: u64)
        ensures most == vstd::math::min(self.limits().max_entry_bytes + 1, u64::MAX as int),
    {
        self.limits.max_entry_bytes.saturating_add(1)
    }

    /// Counts a file of which `written` bytes were written and that the
    /// archive says has `declared`.
    pub(super) fn write(&mut self, written: u64, declared: u64) -> (result: Result<(), Refusal>)
        requires old(self).holds(),
        ensures charged(*old(self), *final(self), written, declared, result),
    {
        if written > self.limits.max_entry_bytes {
            return Err(Refusal::EntryTooLarge);
        }
        if written > self.limits.max_total_bytes - self.written {
            return Err(Refusal::ArchiveTooLarge);
        }
        if written != declared {
            return Err(Refusal::Truncated { declared, written });
        }
        self.written += written;
        Ok(())
    }

    /// Ends the extraction.  An archive without the prefix is refused, even
    /// if it is empty.
    pub(super) fn finish(&self) -> (result: Result<(), Refusal>)
        requires self.holds(),
        ensures
            result is Ok ==> {
                let (tree, most) = (self.tree(), self.limits().max_entries);
                &&& consistent(tree.claims()) && described(tree.claims(), tree.files(), tree.dirs())
                &&& forall|i: int| 0 <= i < tree.claims().len() ==> stays_below(#[trigger] tree.claims()[i].parts)
                &&& self.entries() <= most && tree.dirs().len() <= most
                &&& self.written() <= self.limits().max_total_bytes
            },
            match result {
                Ok(()) => self.options().strip_prefix is Some ==> exists|i: int|
                    0 <= i < self.names().len() && kept(#[trigger] self.names()[i]).len() > 0,
                Err(refusal) => {
                    &&& refusal == Refusal::Path(PathError::MissingPrefix) && self.options().strip_prefix is Some
                    &&& forall|i: int| 0 <= i < self.names().len() ==> kept(#[trigger] self.names()[i]).len() == 0
                },
            },
    {
        proof { self.tree.lemma_consistent(); }
        if self.options.strip_prefix.is_some() && !self.saw_prefix {
            return Err(Refusal::Path(PathError::MissingPrefix));
        }
        Ok(())
    }
}

} // verus!
