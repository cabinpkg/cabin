use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::process::Command;

use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::iter::IteratorSpec;

use crate::PackageError;
use crate::archive::{PackageFile, rel_str};

/// Query only the files the walker retained. Neither an excluded output
/// directory nor an ignored file outside the package can refuse it.
pub(super) fn check_default_files(root: &Path, files: &[PackageFile]) -> Result<(), PackageError> {
    let mut ignored = ignored_files(root, files).map_err(|source| PackageError::GitIndex {
        root: root.to_path_buf(),
        source,
    })?;
    check_count(ignored.len()).map_err(|(shown, more)| {
        ignored.sort_unstable();
        let mut paths = ignored[..shown].join(", ");
        if more != 0 {
            use std::fmt::Write;
            write!(paths, ", and {more} more").unwrap();
        }
        PackageError::IgnoredFiles { paths }
    })
}

/// Gitfiles mark submodules and linked worktrees. A plain directory
/// called .git without a HEAD is not a checkout. Use the closest marker
/// so a nested repository supplies its own rules and index.
///
/// vstd has no model of `Path::ancestors`, marker metadata or path
/// components. On a stable tree we rely on one lazy probe per parent,
/// nearest first, with `strip_prefix` measuring depth from that checkout.
/// `default_archive_stops_at_the_first_checkout_or_probe_error` exercises
/// this order with a symlink loop above a valid checkout.
///
/// Path ordering and `BTreeMap::entry` are also outside vstd. Each retained
/// file with a checkout must reach exactly one group under the returned
/// key, relative to its base.
/// `default_archive_consults_the_nested_checkout_and_stops_on_git_errors`
/// checks both indexes in a single archive and a failure in the nested one.
fn ignored_files(root: &Path, files: &[PackageFile]) -> io::Result<Vec<String>> {
    let mut groups = BTreeMap::new();
    for file in files {
        let mut probes = file
            .abs_path
            .ancestors()
            .skip(1)
            .map(|dir| -> io::Result<_> {
                let git = dir.join(".git");
                let pointer = git.is_file();
                // A symbolic HEAD can name an unborn or packed branch.
                let head = git.join("HEAD");
                let link = !pointer && head.is_symlink();
                let present = !pointer && !link && head.try_exists()?;
                let depth = root.strip_prefix(dir).ok().map(|p| p.components().count());
                Ok(query_root(root, dir, depth, pointer, link, present))
            });
        if let Some(key) = first_checkout(&mut probes)? {
            groups
                .entry(key)
                .or_insert_with(Vec::new)
                .push(rel_str(key.0, &file.abs_path));
        }
    }

    let mut ignored = Vec::new();
    for ((base, levels), paths) in groups {
        let rules = ancestor_rules(levels);
        // Even at 256 bytes per archive path, leave room for quoting and
        // Git itself on a Windows command line.
        for chunk in paths.chunks(64) {
            let names = list_ignored(base, &rules, chunk)?;
            ignored.extend(
                names
                    .split_terminator('\0')
                    .map(|name| rel_str(root, &base.join(name))),
            );
        }
    }
    Ok(ignored)
}

/// Git owns both the ignore language and tracking, including case handling.
/// Disable global excludes and the filesystem monitor. A hook can leave
/// environment overrides pointing at an unrelated repository or index.
/// The literal pathspecs are UTF-8 file names checked by the archive walk.
/// Verus cannot check `Command::output` or the index. We rely on Git to
/// return only ignored untracked paths, relative to `base`, NUL-separated.
/// `default_archive_distinguishes_git_tracking_from_pattern_matches` checks
/// this with tracked and untracked inputs and repository-local exclusions.
fn list_ignored(base: &Path, rules: &[String], paths: &[String]) -> io::Result<String> {
    let output = Command::new("git")
        .current_dir(base)
        .env_remove(cabin_env::CABIN_REGISTRY_TOKEN)
        .env_remove(cabin_env::ACTIONS_ID_TOKEN_REQUEST_TOKEN)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_GLOB_PATHSPECS")
        .env_remove("GIT_NOGLOB_PATHSPECS")
        .env_remove("GIT_ICASE_PATHSPECS")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "--no-optional-locks",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.excludesFile=",
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
        ])
        .args(rules)
        .arg("--")
        .args(paths)
        .output()?;
    let bytes = listing(
        output.status.success(),
        output.stderr.is_empty(),
        output.stdout,
    )
    .ok_or_else(|| io::Error::other("git ls-files must succeed without diagnostics"))?;
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

verus! {

/// Given lazy nearest-first probes, stop at the first checkout or I/O
/// error. A more distant ancestor must not affect that answer.
fn first_checkout<T, E, I: Iterator<Item = Result<Option<T>, E>>>(
    probes: &mut I,
) -> (result: Result<Option<T>, E>)
    ensures (*old(probes)).obeys_prophetic_iter_laws() ==> {
        let all = (*old(probes)).remaining();
        let left = (*final(probes)).remaining();
        let i = all.len() - left.len() - 1;
        &&& left.is_suffix_of(all)
        &&& if result == Ok(None) {
            &&& left.len() == 0
            &&& forall|j: int| 0 <= j < all.len() ==> #[trigger] all[j] == Ok(None)
        } else {
            &&& 0 <= i < all.len()
            &&& result == all[i]
            &&& forall|j: int| 0 <= j < i ==> #[trigger] all[j] == Ok(None)
        }
    },
{
    probes.find(|answer: &Result<Option<T>, E>| -> (stop: bool)
        ensures stop == (*answer != Ok(None)),
    { !matches!(answer, Ok(None)) }).unwrap_or(Ok(None))
}

/// The caller visits ancestors nearest first. Depth counts the components
/// of the canonical package path below the checkout, or is absent when
/// the checkout itself is inside the package.
fn query_root<T>(root: T, dir: T, depth: Option<usize>, pointer: bool, link: bool, present: bool)
    -> (base: Option<(T, usize)>)
    ensures
        base is Some <==> pointer || link || present,
        (pointer || link || present) && depth is Some ==> base == Some((root, depth->Some_0)),
        (pointer || link || present) && depth is None ==> base == Some((dir, 0usize)),
{
    if pointer || link || present {
        Some(match depth {
            Some(n) => (root, n),
            None => (dir, 0),
        })
    } else {
        None
    }
}

spec fn ancestor_rule(level: int) -> Seq<char>
    decreases level,
{
    if level <= 0 { "--exclude=!/"@ } else { ancestor_rule(level - 1) + "*/"@ }
}

/// Git stops at ignored directories. Allow descent through the package
/// directory and its ancestors only. The trailing slash matches directories
/// and the leading slash anchors each level at the checkout root. All
/// candidate files and their subdirectories are deeper than these rules.
fn ancestor_rules(depth: usize) -> (rules: Vec<String>)
    ensures
        rules@.len() == depth,
        forall|i: int| 0 <= i < depth ==> #[trigger] rules@[i]@ == ancestor_rule(i + 1),
{
    let mut rules: Vec<String> = Vec::new();
    let mut rule = String::from_str("--exclude=!/");
    while rules.len() < depth
        invariant
            rules@.len() <= depth,
            rule@ == ancestor_rule(rules@.len() as int),
            forall|i: int| 0 <= i < rules@.len() ==> #[trigger] rules@[i]@ == ancestor_rule(i + 1),
        decreases depth - rules@.len(),
    {
        rule.push_str("*/");
        rules.push(rule.clone());
    }
    rules
}

/// Git can warn about an unreadable ignore file and still exit successfully.
/// A failed or noisy query cannot certify a clean selection.
fn listing<T>(success: bool, quiet: bool, output: T) -> (names: Option<T>)
    ensures names == if success && quiet { Some(output) } else { None },
{
    if success && quiet { Some(output) } else { None }
}

/// Refuse every nonempty set. The diagnostic names the first five files.
fn check_count(count: usize) -> (result: Result<(), (usize, usize)>)
    ensures
        result is Ok <==> count == 0,
        result is Err ==> {
            let (shown, more) = result->Err_0;
            &&& shown == if count > 5 { 5usize } else { count }
            &&& shown + more == count
        },
{
    if count == 0 {
        Ok(())
    } else {
        let shown = count.min(5);
        Err((shown, count - shown))
    }
}

} // verus!
