//! Where the name of an archive entry puts it.
//!
//! [`fate`] says so for every name, and Verus proves that [`place`] gives
//! that answer: what is written goes below the destination, to a path of
//! portable components.  How an operating system reads that path is not
//! part of the proof.

#[cfg(verus_only)]
use cabin_fs::path::{
    PortabilityViolation, components, git_dir_name, lemma_no_slash, portable,
    precompiled_header_name, views, violates,
};
use cabin_fs::path::{
    component_portability, is_git_dir_name, is_precompiled_header_name, path_components,
};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::utf8::encode_utf8;

verus! {

/// Why a name has no destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PathError {
    Unsafe,
    /// The name does not start with the prefix that is to be stripped.
    MissingPrefix,
}

/// What a name means for its entry.
#[cfg(verus_only)]
pub(super) ghost enum Fate {
    Refused(PathError),
    /// There is nothing to write.
    LeftOut,
    /// The components of the path below the destination.
    At(Seq<Seq<char>>),
}

pub(super) open spec fn counts() -> spec_fn(Seq<char>) -> bool {
    |part: Seq<char>| part.len() > 0 && part != "."@
}

/// The components that count: `a//./b/` is `a/b`.
pub(super) open spec fn kept(name: Seq<char>) -> Seq<Seq<char>> {
    components(name).filter(counts())
}

/// Whether the name ends in a component that counts, as the name of a file
/// does: `a/` and `a/.` name directories.
pub(super) open spec fn names_file(name: Seq<char>) -> bool {
    counts()(components(name).last())
}

/// A name that an extraction can leave out: of a Git directory or a
/// precompiled header.
pub(super) open spec fn excluded(part: Seq<char>) -> bool {
    git_dir_name(encode_utf8(part)) || precompiled_header_name(encode_utf8(part))
}

/// A portable name does not end in a dot, so `..` is not one.
pub(super) open spec fn allowed(part: Seq<char>, leave_out: bool) -> bool {
    portable(part) || leave_out && excluded(part)
}

pub(super) open spec fn safe(name: Seq<char>, leave_out: bool) -> bool {
    &&& !(name.len() > 0 && name[0] == '/')
    &&& forall|i: int| 0 <= i < kept(name).len() ==> allowed(#[trigger] kept(name)[i], leave_out)
}

pub(super) open spec fn below(name: Seq<char>, prefix: Option<&str>) -> Seq<Seq<char>> {
    if prefix is Some && kept(name).len() > 0 { kept(name).skip(1) } else { kept(name) }
}

/// The rules in order.  A name such as `./` is the destination itself,
/// unless a prefix is to be stripped.
pub(super) open spec fn fate(name: Seq<char>, prefix: Option<&str>, leave_out: bool) -> Fate {
    let rest = below(name, prefix);
    if !safe(name, leave_out) {
        Fate::Refused(PathError::Unsafe)
    } else if prefix is Some && kept(name).len() > 0 && kept(name)[0] != prefix->Some_0@ {
        Fate::Refused(PathError::MissingPrefix)
    } else if rest.len() == 0 && (prefix is Some || name.len() == 0) {
        Fate::LeftOut
    } else if leave_out && exists|i: int| 0 <= i < rest.len() && excluded(#[trigger] rest[i]) {
        Fate::LeftOut
    } else {
        Fate::At(rest)
    }
}

/// Each part names one thing in its directory, on every platform.
pub(super) open spec fn stays_below(parts: Seq<Seq<char>>) -> bool {
    forall|i: int| 0 <= i < parts.len() ==> {
        &&& portable(#[trigger] parts[i]) && !parts[i].contains('/')
        &&& parts[i].len() > 0 && parts[i] != "."@ && parts[i] != ".."@
    }
}

/// This holds whatever the options are.
pub(super) proof fn lemma_destination(name: Seq<char>, prefix: Option<&str>, leave_out: bool)
    ensures fate(name, prefix, leave_out) matches Fate::At(rest) ==> stays_below(rest),
{
    if let Fate::At(rest) = fate(name, prefix, leave_out) {
        assert forall|i: int| 0 <= i < rest.len() implies {
            &&& portable(#[trigger] rest[i]) && !rest[i].contains('/')
            &&& rest[i].len() > 0 && rest[i] != "."@ && rest[i] != ".."@
        } by {
            let at = if prefix is Some { i + 1 } else { i };
            assert(rest[i] == kept(name)[at]);
            components(name).lemma_filter_pred(counts(), at);
            lemma_kept(components(name), at);
            lemma_no_slash(name, components(name).index_of(rest[i]));
            assert(allowed(kept(name)[at], leave_out));
            reveal_strlit("..");
            assert(!violates(rest[i], PortabilityViolation::TrailingDot));
        }
    }
}

proof fn lemma_kept(names: Seq<Seq<char>>, i: int)
    requires 0 <= i < names.filter(counts()).len(),
    ensures names.contains(names.filter(counts())[i]),
    decreases names.len(),
{
    reveal(Seq::filter);
    let before = names.drop_last();
    if i < before.filter(counts()).len() {
        lemma_kept(before, i);
        assert(names[before.index_of(before.filter(counts())[i])] == before.filter(counts())[i]);
    } else {
        assert(names[names.len() - 1] == names.last());
    }
}

fn is_excluded(part: &str) -> (found: bool)
    ensures found == excluded(part@),
{
    is_git_dir_name(part) || is_precompiled_header_name(part)
}

fn is_allowed(part: &str, leave_out: bool) -> (allow: bool)
    ensures allow == allowed(part@, leave_out),
{
    leave_out && is_excluded(part) || component_portability(part).is_none()
}

pub(super) fn is_file_name(name: &str) -> (is: bool)
    ensures is == names_file(name@),
{
    let parts = path_components(name);
    assert(views(parts@).len() == parts@.len());
    match parts.last() {
        Some(part) => !part.is_empty() && part.as_str() != ".",
        None => false,
    }
}

/// The components of `name` that count, if the name is safe.
fn safe_components(name: &str, leave_out: bool) -> (result: Option<Vec<String>>)
    ensures
        match result {
            Some(parts) => safe(name@, leave_out) && views(parts@) == kept(name@),
            None => !safe(name@, leave_out),
        },
{
    if name.unicode_len() > 0 && name.get_char(0) == '/' {
        return None;
    }
    let all = path_components(name);
    let ghost names = components(name@);
    let mut parts: Vec<String> = Vec::new();
    for part in seen: all
        invariant
            views(seen.seq()) == names,
            names == components(name@),
            views(parts@) == names.take(seen.index() as int).filter(counts()),
            forall|i: int| 0 <= i < parts@.len() ==> allowed(#[trigger] views(parts@)[i], leave_out),
    {
        let ghost at = seen.index() as int;
        let ghost before = views(parts@);
        proof {
            assert(names[at] == part@);
            assert(names.take(at + 1).drop_last() =~= names.take(at));
            assert(names.take(at + 1).filter(counts()) == if counts()(part@) { before.push(part@) } else { before }) by {
                reveal(Seq::filter);
            }
        }
        if !part.is_empty() && part.as_str() != "." {
            if !is_allowed(part.as_str(), leave_out) {
                proof {
                    names.lemma_filter_contains(counts(), at);
                    let i = kept(name@).index_of(names[at]);
                    assert(!allowed(kept(name@)[i], leave_out));
                }
                return None;
            }
            parts.push(part);
            assert(views(parts@) =~= before.push(part@));
        }
    }
    assert(names.take(names.len() as int) =~= names);
    Some(parts)
}

fn any_excluded(parts: &[String]) -> (found: bool)
    ensures found == exists|i: int| 0 <= i < parts@.len() && excluded(#[trigger] views(parts@)[i]),
{
    for part in seen: parts
        invariant forall|i: int| 0 <= i < seen.index() ==> !excluded(#[trigger] views(parts@)[i]),
    {
        if is_excluded(part.as_str()) {
            assert(excluded(views(parts@)[seen.index() as int]));
            return true;
        }
    }
    false
}

/// Applies the rules of [`fate`].  `saw_prefix` becomes true at the first
/// name that starts with the prefix.
pub(super) fn place(name: &str, prefix: Option<&str>, leave_out: bool, saw_prefix: &mut bool)
    -> (result: Result<Option<Vec<String>>, PathError>)
    ensures
        match result {
            Err(error) => fate(name@, prefix, leave_out) == Fate::Refused(error),
            Ok(None) => fate(name@, prefix, leave_out) is LeftOut,
            Ok(Some(parts)) => fate(name@, prefix, leave_out) == Fate::At(views(parts@)),
        },
        result is Ok ==> *final(saw_prefix) == (*old(saw_prefix) || prefix is Some && kept(name@).len() > 0),
{
    let Some(mut parts) = safe_components(name, leave_out) else {
        return Err(PathError::Unsafe);
    };
    let ghost all = views(parts@);
    if let Some(prefix) = prefix {
        if !parts.is_empty() {
            assert(all[0] == parts@[0]@);
            if parts[0].as_str() != prefix {
                return Err(PathError::MissingPrefix);
            }
            *saw_prefix = true;
            parts.remove(0);
            assert(views(parts@) =~= all.skip(1));
        }
        if parts.is_empty() {
            return Ok(None);
        }
    } else if name.is_empty() {
        proof {
            name@.index_of_last_ensures('/');
            assert(components(name@) =~= seq![name@]);
            reveal_with_fuel(Seq::filter, 2);
            assert(kept(name@) =~= seq![]);
        }
        return Ok(None);
    }
    if leave_out && any_excluded(&parts) {
        return Ok(None);
    }
    Ok(Some(parts))
}

} // verus!
