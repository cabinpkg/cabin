//! Plan `CMake` file identities and dependency edges before rendering targets.

use vstd::prelude::*;

verus! {

/// One entry of a target's flattened link line, in planner order.
pub(crate) struct File<'a> {
    pub path: &'a str,
    pub target: usize,
    pub modular: bool,
    pub links_cxx: bool,
}

/// A C link that takes the archive rules out a C++ runtime requirement
/// on that archive. Its other users can still need C++ for another file.
fn common_cxx(files: &[File], path: &str) -> (yes: bool)
    ensures yes == (forall|i: int| 0 <= i < files.len() && #[trigger] files@[i].path@ == path@ ==>
        files@[i].links_cxx),
{
    for file in rows: files
        invariant forall|i: int| 0 <= i < rows.index() && #[trigger] files@[i].path@ == path@ ==>
            files@[i].links_cxx,
    {
        if file.path == path && !file.links_cxx {
            assert(files@[rows.index() as int].path@ == path@);
            return false;
        }
    }
    true
}

pub(crate) open spec fn shared(files: Seq<File>, path: Seq<char>, count: usize) -> bool {
    count > 1 && exists|i: int| 0 <= i < files.len() && files[i].modular && #[trigger] files[i].path@ == path
}

pub(crate) open spec fn first(files: Seq<File>, path: Seq<char>, count: usize, id: Option<usize>) -> bool {
    match id {
        Some(i) => {
            &&& count > 1
            &&& i < files.len() && files[i as int].path@ == path && files[i as int].modular
            &&& forall|j: int| 0 <= j < i && files[j].modular ==> #[trigger] files[j].path@ != path
        },
        None => !shared(files, path, count),
    }
}

/// A file used by a module target has a single `CMake` identity. The
/// first such user declares it with the matching imported configuration.
fn shared_file(files: &[File], path: &str, count: usize) -> (id: Option<usize>)
    ensures
        first(files@, path@, count, id),
        id.is_some() == shared(files@, path@, count),
{
    if count <= 1 {
        return None;
    }
    let mut i = 0;
    while i < files.len()
        invariant
            count > 1,
            i <= files.len(),
            forall|j: int| 0 <= j < i && files@[j].modular ==> #[trigger] files@[j].path@ != path@,
        decreases files.len() - i,
    {
        if files[i].modular && files[i].path == path {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub(crate) open spec fn later_in_line(files: Seq<File>, i: int, path: Seq<char>) -> bool {
    exists|j: int| i < j < files.len() && files[j].target == files[i].target && #[trigger] files[j].path@ == path
}

fn follows(files: &[File], i: usize, path: &str) -> (yes: bool)
    requires i < files.len(),
    ensures yes == later_in_line(files@, i as int, path@),
{
    for j in i + 1..files.len()
        invariant
            i < files.len(),
            forall|k: int| i < k < j && files@[k].target == files@[i as int].target ==>
                #[trigger] files@[k].path@ != path@,
    {
        if files[j].target == files[i].target && files[j].path == path {
            return true;
        }
    }
    false
}

pub(crate) open spec fn precedes(files: Seq<File>, from: Seq<char>, to: Seq<char>) -> bool {
    forall|i: int| 0 <= i < files.len() && #[trigger] files[i].path@ == from ==>
        later_in_line(files, i, to)
}

/// A consumer can name another target first. Keep the linker's required
/// order by adding an edge only when every link of `from` already takes
/// `to` after it. Thus no target acquires another's private dependencies.
fn ordered(files: &[File], from: &str, to: &str) -> (yes: bool)
    ensures yes == precedes(files@, from@, to@),
{
    for i in 0..files.len()
        invariant forall|j: int| 0 <= j < i && #[trigger] files@[j].path@ == from@ ==>
            later_in_line(files@, j, to@),
    {
        if files[i].path == from && !follows(files, i, to) {
            return false;
        }
    }
    true
}

/// Only a non-shared first file belongs directly to its public target.
/// A shared file stays on the ordered line and gets its own identity.
pub(crate) fn split<'a>(
    files: &[File], count: usize, own: bool, paths: Vec<&'a str>,
) -> (out: (Option<&'a str>, Vec<&'a str>))
    ensures if own && paths.len() > 0 && !shared(files@, paths@[0]@, count) {
        out.0 == Some(paths@[0]) && out.1@ == paths@.remove(0)
    } else { out.0 == None::<&str> && out.1@ == paths@ },
{
    if own && !paths.is_empty() && shared_file(files, paths[0], count).is_none() {
        let mut paths = paths;
        let path = paths.remove(0);
        (Some(path), paths)
    } else {
        (None, paths)
    }
}

/// The arguments of `Libs` and of `Libs.private`, which pkg-config gives
/// only to a static link. An archive leaves what it links to that; the
/// rest of a link beside a shared library, or for a library without a file
/// of its own, every program needs.
pub(crate) fn pkg_config_lines(own: Option<String>, rest: Vec<String>, dynamic: bool) -> (out: (
    Vec<String>,
    Vec<String>,
))
    ensures
        out.0@ + out.1@ == (match own { Some(own) => seq![own], None => seq![] }) + rest@,
        out.1@ == if own.is_some() && !dynamic { rest@ } else { seq![] },
{
    let private = own.is_some() && !dynamic;
    let mut libs = Vec::new();
    if let Some(own) = own {
        libs.push(own);
    }
    if private {
        return (libs, rest);
    }
    let mut rest = rest;
    libs.append(&mut rest);
    (libs, Vec::new())
}

pub(crate) open spec fn edge(
    files: Seq<File>, path: Seq<char>, target: usize, count: usize, i: int, row: Option<usize>,
) -> bool {
    if files[i].target == target && precedes(files, path, files[i].path@) {
        first(files, files[i].path@, count, row)
    } else { row.is_none() }
}

pub(crate) open spec fn successors(
    files: Seq<File>, path: Seq<char>, target: usize, count: usize, after: Seq<usize>,
) -> bool {
    exists|rows: Seq<Option<usize>>| {
        &&& #[trigger] rows.len() == files.len()
        &&& forall|i: int| 0 <= i < rows.len() ==>
            #[trigger] edge(files, path, target, count, i, rows[i])
        &&& after == rows.filter_map(|r: Option<usize>| r)
    }
}

fn dependencies(files: &[File], path: &str, target: usize, count: usize) -> (after: Vec<usize>)
    ensures successors(files@, path@, target, count, after@),
{
    let mut after = Vec::new();
    let ghost mut rows = Seq::<Option<usize>>::empty();
    for i in 0..files.len()
        invariant
            rows.len() == i,
            forall|j: int| 0 <= j < i ==> #[trigger] edge(files@, path@, target, count, j, rows[j]),
            after@ == rows.filter_map(|r: Option<usize>| r),
    {
        let next = &files[i];
        let row = if next.target == target && ordered(files, path, next.path) {
            shared_file(files, next.path, count)
        } else { None };
        let ghost before = after@;
        if let Some(id) = row {
            after.push(id);
            assert(after@ =~= before + seq![id]);
        }
        proof {
            assert(edge(files@, path@, target, count, i as int, row));
            let previous = rows;
            rows = rows.push(row);
            assert(rows.drop_last() =~= previous);
            assert(rows.last() == row);
            assert(after@ == rows.filter_map(|r: Option<usize>| r));
            assert forall|j: int| 0 <= j <= i implies
                #[trigger] edge(files@, path@, target, count, j, rows[j]) by {
                if j < i {
                    assert(edge(files@, path@, target, count, j, previous[j]));
                }
            }
        };
    }
    after
}

pub(crate) enum Link {
    Path,
    Reuse(usize),
    Declare { id: Option<usize>, cxx: bool, after: Vec<usize> },
}

/// Every shared file has exactly one declaring target. A plain archive
/// can instead carry the C++ runtime of a target with no archive of its own.
pub(crate) fn link(
    files: &[File], path: &str, target: usize, count: usize, dynamic: bool, pending: &mut bool,
) -> (out: Link)
    ensures
        *final(pending) == (*old(pending) && (shared(files@, path@, count) || dynamic)),
        match out {
            Link::Path => !shared(files@, path@, count) && (!*old(pending) || dynamic),
            Link::Reuse(i) => first(files@, path@, count, Some(i)) && files@[i as int].target != target,
            Link::Declare { id, cxx, after } => {
                &&& first(files@, path@, count, id)
                &&& successors(files@, path@, target, count, after@)
                &&& match id {
                    Some(i) => {
                        &&& files@[i as int].target == target
                        &&& cxx == (forall|j: int| 0 <= j < files.len() &&
                            #[trigger] files@[j].path@ == path@ ==> files@[j].links_cxx)
                    },
                    None => *old(pending) && !dynamic && cxx,
                }
            },
        },
{
    let id = shared_file(files, path, count);
    let cxx = if let Some(i) = id {
        if files[i].target != target {
            return Link::Reuse(i);
        }
        common_cxx(files, path)
    } else if *pending && !dynamic {
        *pending = false;
        true
    } else {
        return Link::Path;
    };
    let after = dependencies(files, path, target, count);
    Link::Declare { id, cxx, after }
}

} // verus!
