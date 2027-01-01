//! Garbage collection of Cabin's own build outputs.
//!
//! Three facts are kept apart:
//!
//! - **Ownership.**  A path can be collected only if a plan Cabin ran
//!   declared it as an action product ([`plan_products`]) and the run
//!   recorded it in the catalog under `<build-dir>/.cabin-gc/`.  Nothing
//!   is inferred from a directory, a file name, or a suffix, so a
//!   file without a record is not collected: one that Cabin did not plan,
//!   or an output whose record was lost.
//! - **Liveness.**  Commands that use build outputs hold [`BuildDirLock`]
//!   shared from before they record their use until they stop using the
//!   outputs; collection holds it exclusively.
//! - **Age.**  Use is counted in *active days*: UTC days on which some
//!   command recorded a use of this build directory.  An idle period
//!   ages nothing, and a clock jump in either direction moves the count
//!   by at most one day (a clock that keeps crossing midnight back and
//!   forth, as when machines whose clocks disagree share the directory,
//!   counts every forward crossing).  Products recorded as used on the
//!   current or the previous active day are never collected, whatever
//!   the policy, which also covers children (Ninja, a compiler, a test)
//!   that outlive a killed `cabin` for at least a day.
//!
//! Whether existing bytes are fresh enough to reuse stays Ninja's call:
//! collection only removes files (and directories left empty), and
//! Ninja rebuilds a missing output.
//!
//! The catalog is two files: `state.json`, the active-day clock and
//! the plans recorded on the current active day, and `catalog.json`,
//! each product's stamp.  Catalog files are replaced by rename but not
//! synced (see `store`); one that cannot be read, or was written by a
//! newer format, authorizes no removal.  Commands record one at a time
//! under the catalog's own lock, since two rewriting `catalog.json` from
//! the same snapshot would lose one's update.  The last plans recorded
//! on the current active day are remembered by digest, and recording one of
//! them again reads only `state.json`: collection never lowers a stamp of
//! the current day, so the `catalog.json` that this Cabin wrote with it
//! still holds everything it would write.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::num::NonZeroU32;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use camino::{Utf8Path, Utf8PathBuf};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use vstd::prelude::*;

use cabin_driver::{BuildAction, Dialect};

use crate::clean::CleanError;
use crate::graph::BuildGraph;

#[cfg_attr(verus_only, verus::untrusted)]
mod clock;
#[verus_verify]
mod group;
mod lock;
#[verus_verify]
mod select;
#[verus_verify]
mod stamp;
#[cfg(test)]
mod tests;

use clock::State;
pub use lock::{BuildDirLock, LOCK_FILENAME};

/// Directory under the build directory that holds the catalog.
pub const CATALOG_DIR: &str = ".cabin-gc";
const STATE_FILE: &str = "state.json";
const CATALOG_FILE: &str = "catalog.json";
// Version 2 could claim a depfile for /showIncludes or MASM.
// Its stamps do not distinguish those paths from real products.
#[verus_verify]
const FORMAT_VERSION: u32 = 3;

/// Default [`Policy::max_age`], in active days.
pub const DEFAULT_MAX_AGE: NonZeroU32 = NonZeroU32::new(30).unwrap();

/// What a collection removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// Remove products last used more than this many active days ago.
    pub max_age: NonZeroU32,
    /// After the age rule, remove the least recently used products
    /// until the tracked products' logical size fits, sparing those
    /// used on the current or previous active day.
    pub max_size: Option<u64>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            max_age: DEFAULT_MAX_AGE,
            max_size: None,
        }
    }
}

/// Errors from recording use or collecting.
#[derive(Debug, Error)]
pub enum GcError {
    #[error(transparent)]
    UnsafeBuildDir(#[from] CleanError),

    #[error("refusing to use {}: it is not a directory", .0.display())]
    UnsafeCatalog(PathBuf),

    #[error(
        "{} was written by a newer Cabin (format {found}); collect with that version, or run `cabin clean`",
        path.display()
    )]
    UnsupportedVersion { path: PathBuf, found: u32 },

    #[error("failed to access {}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> GcError + '_ {
    move |source| GcError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// The products Cabin's plans declared, with the active day each was
/// last used.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u32,
    /// Product paths relative to the build directory, `/`-separated ->
    /// active-day index of last use.
    entries: BTreeMap<String, u64>,
}

impl Catalog {
    fn new() -> Self {
        Self {
            version: FORMAT_VERSION,
            entries: BTreeMap::new(),
        }
    }

    fn is_valid(&self) -> bool {
        self.entries.keys().all(|rel| is_valid_relative(rel))
    }
}

#[derive(Deserialize)]
struct Header {
    version: u32,
}

#[verus_verify]
enum Loaded<T> {
    Missing,
    Unreadable,
    Newer(u32),
    Ok(T),
}

/// `loaded`, or the format of the newer Cabin that wrote it.
#[verus_spec(known =>
    ensures
        known == match loaded {
            Loaded::Newer(found) => Err(found),
            _ => Ok(loaded),
        },
)]
fn known<T>(loaded: Loaded<T>) -> Result<Loaded<T>, u32> {
    match loaded {
        Loaded::Newer(found) => Err(found),
        loaded => Ok(loaded),
    }
}

fn load<T: DeserializeOwned>(path: &Path) -> Result<Loaded<T>, GcError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Loaded::Missing),
        Err(err) => return Err(io_err(path)(err)),
    };
    let Ok(header) = serde_json::from_slice::<Header>(&bytes) else {
        return Ok(Loaded::Unreadable);
    };
    if header.version > FORMAT_VERSION {
        return Ok(Loaded::Newer(header.version));
    }
    Ok(match serde_json::from_slice(&bytes) {
        Ok(value) if header.version == FORMAT_VERSION => Loaded::Ok(value),
        _ => Loaded::Unreadable,
    })
}

/// [`load`] that refuses a file in the format of a newer Cabin.
fn load_known<T: DeserializeOwned>(path: &Path) -> Result<Loaded<T>, GcError> {
    known(load(path)?).map_err(|found| GcError::UnsupportedVersion {
        path: path.to_path_buf(),
        found,
    })
}

/// Staged in a file `create_new` makes, which never opens through a
/// symlink, and renamed over `path`, which replaces whatever is there
/// rather than writing through it.  Not synced: the catalog guides the
/// collection policy, never a build.  An OS crash can lose or reorder
/// these writes, so a product can look older than it is (a lost stamp,
/// or a remembered plan whose stamps were lost) until its plan records
/// again on a later active day, which costs at most a rebuild; a file
/// the crash leaves unparsable authorizes no removal.
fn store<T: Serialize>(path: &Path, value: &T) -> Result<(), GcError> {
    use std::io::Write as _;
    let bytes = serde_json::to_vec(value).expect("catalog records serialize");
    let staging = path.with_extension(format!("{}.tmp", std::process::id()));
    // Left by a process that died with this id.
    let _ = fs::remove_file(&staging);
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)
        .and_then(|mut file| file.write_all(&bytes))
        .map_err(io_err(&staging))?;
    fs::rename(&staging, path).map_err(io_err(path))
}

/// Today as a UTC day number, the clock [`record_use`] takes.
#[must_use]
pub fn today() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() / 86_400)
}

verus! {

/// Borrow each spelling without changing order or collapsing repeated products.
pub open spec fn product_paths<'a>(files: Seq<Utf8PathBuf>) -> Seq<&'a Utf8Path> {
    files.map_values(|file: Utf8PathBuf| crate::trusted::borrowed(&file))
}

#[verifier::prophetic]
pub open spec fn supplied<F>(
    dialect: Dialect, actions: Seq<BuildAction>, products: F,
    rows: Seq<Vec<&Utf8PathBuf>>, files: Seq<&Utf8Path>,
) -> bool where
    F: Fn(Dialect, &BuildAction) -> Vec<&Utf8PathBuf>,
{
    &&& rows.len() == actions.len()
    &&& forall|i: int| 0 <= i < actions.len() ==>
        #[trigger] products.ensures((dialect, &actions[i]), rows[i])
    &&& files == rows.map_values(|row: Vec<&Utf8PathBuf>|
        product_paths(cabin_driver::products::paths(row@))).flatten_alt()
}

/// Products of every action, in plan order. This calls `products` for
/// the whole graph before returning. Supply the writer's function,
/// defined for every action under the plan's dialect.
pub fn plan_products<F>(
    graph: &BuildGraph,
    products: F,
) -> (files: std::vec::IntoIter<&Utf8Path>) where
    F: Fn(Dialect, &BuildAction) -> Vec<&Utf8PathBuf>,
    requires
        forall|i: int| 0 <= i < graph.actions@.len() ==>
            products.requires((graph.dialect, &graph.actions@[i])),
    ensures
        vstd::std_specs::iter::IteratorSpec::decrease(&files) is Some,
        exists|rows: Seq<Vec<&Utf8PathBuf>>| #[trigger] supplied(
            graph.dialect, graph.actions@, products, rows,
            vstd::std_specs::iter::IteratorSpec::remaining(&files)),
{
    let mut files = Vec::new();
    let ghost mut rows: Seq<Vec<&Utf8PathBuf>> = Seq::empty();
    for action in actions: &graph.actions
        invariant
            forall|i: int| 0 <= i < graph.actions@.len() ==>
                products.requires((graph.dialect, &graph.actions@[i])),
            supplied(graph.dialect, graph.actions@.take(actions.index() as int), products, rows, files@),
    {
        let row = products(graph.dialect, action);
        let ghost before = files@;
        let ghost paths = product_paths(cabin_driver::products::paths(row@));
        for path in items: &row
            invariant
                files@ == before + paths.take(items.index() as int),
                paths == product_paths(cabin_driver::products::paths(row@)),
        {
            files.push(path.as_path());
            proof {
                let j = items.index() as int;
                assert(paths[j] == crate::trusted::borrowed(*path));
                assert(paths.take(j + 1) =~= paths.take(j).push(paths[j]));
            };
        }
        proof {
            let previous = rows;
            rows = rows.push(row);
            let i = actions.index() as int;
            assert(graph.actions@[i] == *action);
            assert forall|j: int| 0 <= j <= i implies
                #[trigger] products.ensures((graph.dialect, &graph.actions@[j]), rows[j]) by {
                if j < i {
                    assert(products.ensures((graph.dialect, &graph.actions@.take(i)[j]), previous[j]));
                }
            }
            let lists = rows.map_values(|r: Vec<&Utf8PathBuf>|
                product_paths(cabin_driver::products::paths(r@)));
            assert(lists.drop_last() =~= previous.map_values(|r: Vec<&Utf8PathBuf>|
                product_paths(cabin_driver::products::paths(r@))));
            assert(lists.last() == paths);
            assert(files@ == lists.flatten_alt());
        };
    }
    let files = files.into_iter();
    proof {
        assert(graph.actions@.take(graph.actions@.len() as int) =~= graph.actions@);
        assert(supplied(graph.dialect, graph.actions@, products, rows,
            vstd::std_specs::iter::IteratorSpec::remaining(&files)));
    }
    files
}

} // verus!

/// Record that the products under `build_dir` were used today: count
/// `today` as an active day and stamp each product with it.  The caller
/// holds [`BuildDirLock`] shared, from before this call until it stops
/// using the products.  Returns whether a collection is due: the first
/// use that advances the count makes one due until a complete collection
/// runs.  A catalog in a newer format is left alone and makes none due, except
/// that an older state beside it answers alone for a plan it remembers as
/// recorded `today`.
///
/// # Errors
/// [`GcError::Io`] when the catalog cannot be read or written, and
/// [`GcError::UnsafeCatalog`] when it is not a real directory.  Callers
/// fail the command: a use that is not recorded could let a later
/// collection treat these products as unused.
#[tracing::instrument(level = "debug", skip_all, fields(products = tracing::field::Empty))]
pub fn record_use<'a>(
    build_dir: &Path,
    products: impl IntoIterator<Item = &'a Utf8Path>,
    today: u64,
) -> Result<bool, GcError> {
    let catalog = build_dir.join(CATALOG_DIR);
    fs::create_dir_all(&catalog).map_err(io_err(&catalog))?;
    // `create_dir_all` accepts a symlinked directory; writing through
    // one would let it redirect the catalog.
    if !is_real_dir(&catalog)? {
        return Err(GcError::UnsafeCatalog(catalog));
    }

    let products: Vec<&Utf8Path> = products.into_iter().collect();
    let plan = plan_digest(&products);
    let state_path = catalog.join(STATE_FILE);
    if let Loaded::Ok(state) = load::<State>(&state_path)?
        && state.recorded(today, &plan)
    {
        return Ok(state.due());
    }

    // The build directory lock's mechanism, on the catalog: held only
    // while recording, so commands sharing the build directory wait on
    // each other no longer than that.  A whole `cabin clean` removes its
    // file with the catalog, which no command holds or waits on then:
    // Cabin records only under the build directory lock held shared,
    // and that clean holds it exclusively.
    let _recording = BuildDirLock::exclusive(&catalog, || {})?;
    let mut state = match load::<State>(&state_path)? {
        Loaded::Ok(state) => state,
        // A lost clock restarts at 1; products stamped under the old
        // one look newer than everything and are kept.  It remembers
        // no plan, so the recording below stores it.
        Loaded::Missing | Loaded::Unreadable => State::new(today),
        Loaded::Newer(_) => return Ok(false),
    };

    // `catalog.json` is written before `state.json`, so a remembered plan
    // never vouches for stamps not yet written.  A catalog that was not
    // loaded is replaced without its stamps (those files are never
    // collected, the safe direction), so the state written forgets every
    // remembered plan; if that write fails, they record again on the
    // next active day.
    let catalog_path = catalog.join(CATALOG_FILE);
    let mut tracked = match load::<Catalog>(&catalog_path)? {
        Loaded::Ok(tracked) if tracked.is_valid() => tracked,
        Loaded::Newer(_) => return Ok(false),
        _ => {
            state.plans.clear();
            Catalog::new()
        }
    };
    let relative: Vec<String> = products
        .iter()
        .filter_map(|product| relative_to(build_dir, product))
        .collect();
    let (catalog_changed, state_changed) =
        state.record(&mut tracked.entries, &relative, plan, today);
    if catalog_changed {
        store(&catalog_path, &tracked)?;
    }
    if state_changed {
        store(&state_path, &state)?;
    }
    tracing::Span::current().record("products", relative.len());
    Ok(state.due())
}

/// Inputs to [`collect`].  The safety fields match
/// [`crate::clean::CleanRequest`]'s, and refuse the same build
/// directories except a link (see [`validate_build_dir`]).
#[derive(Debug, Clone)]
pub struct CollectRequest<'a> {
    /// Resolved absolute build directory (without a `--target` triple).
    pub build_dir: &'a Path,
    pub workspace_root: &'a Path,
    pub package_roots: &'a [PathBuf],
    pub protected_source_paths: &'a [PathBuf],
    pub policy: Policy,
    /// Report what would be removed without removing or recording
    /// anything.
    pub dry_run: bool,
    /// Stop removing files once removal has taken this long; the rest
    /// waits for a later collection.  Timed from the first removal, not
    /// the catalog scan, and checked between files, so every collection
    /// with something to remove makes progress.
    pub time_limit: Option<Duration>,
}

/// Why a product is collected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Last used this many active days ago, more than the policy keeps.
    Unused { days: u64 },
    /// Among the least recently used when the tracked products exceeded
    /// the size budget.
    SizeBudget,
}

/// One collected product.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collected {
    pub path: PathBuf,
    /// Logical size (the file's length), not allocated storage.
    pub bytes: u64,
    pub reason: Reason,
}

/// Outcome of [`collect`].
#[derive(Debug, Default)]
pub struct CollectReport {
    /// Products removed - for a dry run, those that would be - sorted by
    /// path.
    pub collected: Vec<Collected>,
    /// Products that could not be removed; the catalog keeps them for a
    /// later collection.
    pub failed: Vec<(PathBuf, io::Error)>,
    /// Catalog files that could not be read; their products are kept.
    pub unreadable: usize,
    /// Logical size of the tracked products left, when a size budget
    /// was evaluated; above the budget only when products used on the
    /// current or previous active day alone exceed it.
    pub retained_bytes: Option<u64>,
    /// The time limit cut the collection short.
    pub incomplete: bool,
}

impl CollectReport {
    #[must_use]
    pub fn collected_bytes(&self) -> u64 {
        self.collected.iter().map(|c| c.bytes).sum()
    }
}

/// Refuse the build directories `cabin clean` refuses, except a link:
/// collection removes only files beneath the directory (and directories
/// left empty there), never the directory itself, so one linked to
/// another disk is fine.
///
/// # Errors
/// [`GcError::UnsafeBuildDir`] for a refused directory.
pub fn validate_build_dir(req: &CollectRequest<'_>) -> Result<(), GcError> {
    match crate::clean::validate_safe_build_dir(
        req.build_dir,
        req.workspace_root,
        req.package_roots,
        req.protected_source_paths,
    ) {
        Ok(()) | Err(CleanError::SymlinkBuildDir(_)) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// Remove the products the catalog shows unused under `req.policy`.
/// The caller holds [`BuildDirLock`] exclusively, except for a dry run,
/// which only reads.  Every candidate is checked again just before it
/// is removed: only a regular file reached through real directories is
/// removed, and anything else drops out of the catalog untouched.
///
/// # Errors
/// [`GcError::UnsafeBuildDir`] when [`validate_build_dir`] refuses the
/// build directory, [`GcError::UnsupportedVersion`] when a
/// newer Cabin owns the catalog, [`GcError::UnsafeCatalog`] when the
/// catalog is not a real directory, and [`GcError::Io`] when the
/// catalog cannot be read or rewritten or the file identities needed
/// for selection cannot be established. A removal failure is reported
/// in [`CollectReport::failed`] instead.
#[tracing::instrument(level = "info", skip_all, fields(tracked = tracing::field::Empty, collected = tracing::field::Empty, bytes = tracing::field::Empty, failed = tracing::field::Empty))]
pub fn collect(req: &CollectRequest<'_>) -> Result<CollectReport, GcError> {
    validate_build_dir(req)?;
    let mut report = CollectReport::default();
    let catalog = req.build_dir.join(CATALOG_DIR);
    match fs::symlink_metadata(&catalog) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(report),
        Err(err) => return Err(io_err(&catalog)(err)),
        Ok(meta) if !meta.is_dir() => return Err(GcError::UnsafeCatalog(catalog)),
        Ok(_) => {}
    }
    let state_path = catalog.join(STATE_FILE);
    let catalog_path = catalog.join(CATALOG_FILE);
    let state = load_known::<State>(&state_path)?;
    // Before the state counts: a newer Cabin that stopped while it recorded
    // has written only the catalog.
    let loaded = load_known::<Catalog>(&catalog_path)?;
    // Without the clock nothing can be judged old.
    let Loaded::Ok(mut state) = state else {
        return Ok(report);
    };
    let mut tracked = match loaded {
        Loaded::Ok(tracked) if tracked.is_valid() => tracked,
        loaded => {
            if !matches!(loaded, Loaded::Missing) {
                report.unreadable += 1;
            }
            Catalog::new()
        }
    };
    let names: Vec<String> = tracked.entries.keys().cloned().collect();
    let mut entries: Vec<(&str, u64)> = names
        .iter()
        .map(String::as_str)
        .zip(tracked.entries.values().copied())
        .collect();
    let max_age = u64::from(req.policy.max_age.get());
    let Identities {
        sizes,
        group,
        aliases,
        links,
        #[cfg(unix)]
        repeated,
    } = if select::needs_metadata(&entries, state.index, max_age, req.policy.max_size) {
        identify(req.build_dir, &names, req.dry_run)?
    } else {
        Identities::default()
    };
    for (entry, &last) in entries.iter_mut().zip(&group) {
        entry.0 = &names[last];
    }
    let (ages, unused) = select::unused(&entries, state.index, max_age);
    let mut evict: Vec<(&str, Reason)> = unused
        .iter()
        .map(|&i| (names[i].as_str(), Reason::Unused { days: ages[i] }))
        .collect();
    let mut removing_file = unused.iter().any(|&i| sizes[i].is_some());
    if let Some(budget) = req.policy.max_size {
        let (over, retained) = select::size_budget(&entries, state.index, max_age, budget, &sizes);
        if !over.is_empty() {
            removing_file = true;
            // A budget counts just the first spelling of each group. A
            // case-sensitive volume may have a file at every spelling.
            let mut spellings = BTreeMap::<_, Vec<&str>>::new();
            for (&id, name) in group.iter().zip(&names) {
                spellings.entry(id).or_default().push(name);
            }
            for i in over {
                // Try the counted file before an earlier missing spelling
                // can consume the only attempt under a short time limit.
                let counted = names[i].as_str();
                evict.push((counted, Reason::SizeBudget));
                for &name in &spellings[&group[i]] {
                    if name != counted {
                        evict.push((name, Reason::SizeBudget));
                    }
                }
            }
        }
        report.retained_bytes = Some(u64::try_from(retained).unwrap_or(u64::MAX));
    }

    // An output built through a link can have a direct, older path.
    // We cannot rule that out without following the link.
    if removing_file && let Some(i) = links.into_iter().find(|&i| ages[i] <= max_age) {
        return Err(io_err(&req.build_dir.join(&names[i]))(io::Error::other(
            "cannot identify a recent product through a link",
        )));
    }

    // Release the per-entry selection data before the report accumulates
    // a full path for every collected product.
    drop((entries, group, sizes, ages, unused));
    if req.dry_run {
        // A real removal makes later aliases disappear.
        let mut seen = BTreeSet::new();
        for (rel, reason) in evict {
            #[cfg(unix)]
            if repeated.contains(rel) {
                continue;
            }
            if let Ok(Some((path, meta))) = regular_file(req.build_dir, rel)
                && (!aliases.contains(rel) || seen.insert(file_id(&path, &meta, true)?))
            {
                report.collected.push(Collected {
                    path,
                    bytes: meta.len(),
                    reason,
                });
            }
        }
    } else {
        let dropped = remove_products(req, evict, &mut report);
        if !dropped.is_empty() {
            tracked
                .entries
                .retain(|path, _| !dropped.contains(path.as_str()));
            if tracked.entries.is_empty() {
                match fs::remove_file(&catalog_path) {
                    Err(err) if err.kind() != io::ErrorKind::NotFound => {
                        return Err(io_err(&catalog_path)(err));
                    }
                    _ => {}
                }
            } else {
                store(&catalog_path, &tracked)?;
            }
        }
        if !report.incomplete && state.collected != state.index {
            state.collected = state.index;
            store(&state_path, &state)?;
        }
    }
    report.collected.sort_by(|a, b| a.path.cmp(&b.path));
    let span = tracing::Span::current();
    span.record("tracked", names.len());
    span.record("collected", report.collected.len());
    span.record("bytes", report.collected_bytes());
    span.record("failed", report.failed.len());
    Ok(report)
}

/// What tells the files of the tracked products apart.
#[derive(Default)]
struct Identities<'a> {
    /// The size of each product's file, where there is one.
    sizes: Vec<Option<u64>>,
    /// The [group](group::groups) of each product: those that share a
    /// file, or a name but for case.
    group: Vec<usize>,
    /// The products with a link on their path.
    links: Vec<usize>,
    /// For a dry run, the products whose name and that of another one may
    /// be two spellings of one directory entry, which counts once, except
    /// where `repeated` holds one of the two.  Two hard links both count.
    aliases: BTreeSet<&'a str>,
    /// For a dry run, further spellings of a hard link already seen.
    #[cfg(unix)]
    repeated: BTreeSet<&'a str>,
}

/// Look up the file of every product in `names`.
fn identify<'a>(
    build_dir: &Path,
    names: &'a [String],
    dry_run: bool,
) -> Result<Identities<'a>, GcError> {
    let mut found = Identities::default();
    // The last entry of each name but for case, and of each file
    // identity (including short names on mounted volumes).
    let mut matches = Vec::with_capacity(names.len());
    let mut folded = BTreeMap::new();
    let mut files = BTreeMap::new();
    #[cfg(unix)]
    let mut hard_links = BTreeMap::new();
    for (i, name) in names.iter().enumerate() {
        let file =
            product_or_link(build_dir, name).map_err(|err| io_err(&build_dir.join(name))(err))?;
        if file.as_ref().is_some_and(|(_, meta)| meta.is_symlink()) {
            found.links.push(i);
        }
        let file = file.filter(|(_, meta)| meta.is_file());
        found.sizes.push(file.as_ref().map(|(_, meta)| meta.len()));
        let same_file = if let Some((path, meta)) = file {
            let previous = files.insert(file_id(&path, &meta, false)?, i);
            if dry_run {
                #[cfg(unix)]
                let previous =
                    if let Some(id) = hard_link_dir(&path, &meta).map_err(io_err(&path))? {
                        let peer = *hard_links.entry(id).or_insert(i);
                        if peer == i {
                            None
                        } else if Path::new(&names[peer]).file_name() == path.file_name() {
                            // Same parent and basename, even if an ancestor changed case.
                            found.repeated.insert(name.as_str());
                            None
                        } else {
                            Some(peer)
                        }
                    } else {
                        previous
                    };
                if let Some(peer) = previous {
                    found.aliases.insert(names[peer].as_str());
                    found.aliases.insert(name.as_str());
                }
            }
            previous
        } else {
            None
        };
        let same_case = folded.insert(crate::trusted::fold(name), i);
        matches.push((same_file, same_case));
    }
    found.group = group::groups(&matches);
    Ok(found)
}

/// Remove the products in `evict`, in that order, and the directories
/// left empty. Returns the products that are gone, which the catalog
/// need not track any more.
fn remove_products<'a>(
    req: &CollectRequest<'_>,
    evict: Vec<(&'a str, Reason)>,
    report: &mut CollectReport,
) -> BTreeSet<&'a str> {
    let mut dropped = BTreeSet::new();
    // Every directory a removal may have emptied, below the build
    // directory, each tried once after all removals, however many
    // files were removed beneath it.  A profile directory keeps its
    // lock file and `build.ninja`, so it and the directories above it
    // are never emptied.
    let mut emptied: BTreeSet<PathBuf> = BTreeSet::new();
    let deadline = req.time_limit.map(|limit| Instant::now() + limit);
    for (n, (rel, reason)) in evict.into_iter().enumerate() {
        if n > 0 && deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            report.incomplete = true;
            break;
        }
        match remove_product(req.build_dir, rel) {
            Ok(Some((path, bytes))) => {
                // Each directory is inserted with all its ancestors.
                for dir in path.ancestors().skip(1) {
                    if dir == req.build_dir || emptied.contains(dir) {
                        break;
                    }
                    emptied.insert(dir.to_path_buf());
                }
                report.collected.push(Collected {
                    path,
                    bytes,
                    reason,
                });
                dropped.insert(rel);
            }
            Ok(None) => {
                dropped.insert(rel);
            }
            Err(err) => report.failed.push((req.build_dir.join(rel), err)),
        }
    }
    // Deepest first, so each directory is tried after the ones it held,
    // whichever spelling a case-insensitive file system saw them under.
    // `remove_dir` never removes a directory that still holds anything.
    let mut emptied = Vec::from_iter(emptied);
    emptied.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for dir in &emptied {
        let _ = fs::remove_dir(dir);
    }
    dropped
}

// A shared inode protects every spelling. The preview counts hard
// links separately because unlinking one leaves the others in place.
#[cfg(unix)]
type FileId = (u64, u64, Option<(u64, std::ffi::OsString)>);

#[cfg(unix)]
fn file_id(path: &Path, meta: &fs::Metadata, per_link: bool) -> Result<FileId, GcError> {
    use std::os::unix::fs::MetadataExt as _;
    let link = if per_link && meta.nlink() > 1 {
        Some(link_id(path, meta.ino()).map_err(io_err(path))?)
    } else {
        None
    };
    Ok((meta.dev(), meta.ino(), link))
}

// Only links in the same directory can be one directory entry.
#[cfg(unix)]
fn hard_link_dir(path: &Path, meta: &fs::Metadata) -> io::Result<Option<(u64, u64, u64)>> {
    use std::os::unix::fs::MetadataExt as _;

    if meta.nlink() <= 1 {
        return Ok(None);
    }
    let dir = fs::metadata(path.parent().expect("a product has a parent"))?;
    Ok(Some((meta.dev(), meta.ino(), dir.ino())))
}

// On a case-folding volume realpath can preserve the caller's spelling.
// Use the parent inode and the stored name of this directory entry.
#[cfg(unix)]
fn link_id(path: &Path, inode: u64) -> io::Result<(u64, std::ffi::OsString)> {
    use std::os::unix::fs::{DirEntryExt as _, MetadataExt as _};

    let canonical = cabin_fs::canonicalize(path)?;
    let parent = canonical.parent().expect("a product has a parent");
    let dir = fs::metadata(parent)?.ino();
    let name = canonical.file_name().expect("a product has a name");
    let mut links = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if entry.ino() == inode {
            links.push(entry.file_name());
        }
    }
    Ok((dir, link_alias(name, links)?))
}

#[cfg(unix)]
fn link_alias(
    name: &std::ffi::OsStr,
    mut links: Vec<std::ffi::OsString>,
) -> io::Result<std::ffi::OsString> {
    // Normalization and case folding are independent. Even a unique
    // ASCII case match can identify the wrong link.
    if links.len() > 1 {
        links.retain(|s| s == name);
    }
    match links.as_slice() {
        [stored] => Ok(stored.clone()),
        _ => Err(io::Error::other(
            "cannot distinguish hard links for the GC preview",
        )),
    }
}

#[cfg(not(unix))]
fn file_id(path: &Path, _meta: &fs::Metadata, _per_link: bool) -> Result<PathBuf, GcError> {
    cabin_fs::canonicalize(path).map_err(io_err(path))
}

/// Remove the product at `rel`: `Some` with its path and size when a
/// regular file was removed, `None` when nothing Cabin wrote is there
/// any more.
fn remove_product(build_dir: &Path, rel: &str) -> io::Result<Option<(PathBuf, u64)>> {
    let Some((path, meta)) = regular_file(build_dir, rel)? else {
        return Ok(None);
    };
    match fs::remove_file(&path) {
        Ok(()) => Ok(Some((path, meta.len()))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// The regular file at `rel` under `build_dir` and its metadata, when
/// every directory on the way is a real directory.  A symlink or
/// junction anywhere on the path means it no longer names a file Cabin
/// wrote, so the answer is `None` and nothing is followed:
/// `symlink_metadata` reports a link as neither a file nor a directory.
fn regular_file(build_dir: &Path, rel: &str) -> io::Result<Option<(PathBuf, fs::Metadata)>> {
    Ok(product_or_link(build_dir, rel)?.filter(|(_, meta)| meta.is_file()))
}

/// The product or the first link below the build directory on the way to it.
fn product_or_link(build_dir: &Path, rel: &str) -> io::Result<Option<(PathBuf, fs::Metadata)>> {
    let mut path = build_dir.to_path_buf();
    let mut components = rel.split('/').peekable();
    while let Some(component) = components.next() {
        path.push(component);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) if err.kind() == io::ErrorKind::InvalidFilename => {
                // Plans precede creation. An impossible component is absent,
                // but an overlong full path may still alias a current product.
                #[cfg(unix)]
                {
                    use rustix::fs::{AtFlags, statat};
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    use std::os::unix::fs::OpenOptionsExt as _;
                    // Searching the parent works even if the caller cannot list it.
                    let mut options = fs::File::options();
                    #[cfg(target_os = "linux")]
                    options.custom_flags(libc::O_PATH | libc::O_DIRECTORY);
                    #[cfg(target_os = "macos")]
                    options.custom_flags(libc::O_SEARCH);
                    let dir = options
                        .read(true)
                        .open(path.parent().expect("a product has a parent"))?;
                    if let Err(cause) = statat(&dir, component, AtFlags::SYMLINK_NOFOLLOW)
                        && matches!(
                            io::Error::from(cause).kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::InvalidFilename
                        )
                    {
                        return Ok(None);
                    }
                }
                // NTFS, exFAT and FAT32 limit a single name to 255 UTF-16 units.
                #[cfg(windows)]
                if component.encode_utf16().count() > 255 {
                    return Ok(None);
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        if meta.is_symlink() {
            return Ok(Some((path, meta)));
        }
        if components.peek().is_none() {
            return Ok(meta.is_file().then_some((path, meta)));
        }
        if !meta.is_dir() {
            return Ok(None);
        }
    }
    Ok(None)
}

fn is_real_dir(path: &Path) -> Result<bool, GcError> {
    Ok(fs::symlink_metadata(path).map_err(io_err(path))?.is_dir())
}

/// `product` relative to `build_dir`, `/`-separated, when it lies under
/// it and every component is valid UTF-8 without separators.
fn relative_to(build_dir: &Path, product: &Utf8Path) -> Option<String> {
    let rel = product.as_std_path().strip_prefix(build_dir).ok()?;
    let mut out = String::new();
    for component in rel.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(name.to_str()?);
    }
    is_valid_relative(&out).then_some(out)
}

/// Whether every `/`-separated name in `rel` is one plain path
/// component on this platform, with no separator of its own.  Windows
/// parses `C:x` as a drive prefix, and pushing one replaces the whole
/// path.
fn is_valid_relative(rel: &str) -> bool {
    rel.split('/').all(|name| {
        let mut components = Path::new(name).components();
        matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(part)), None) if part == name
        )
    })
}

/// Names a plan in [`State::plans`]: a digest of its products in plan order.
fn plan_digest(products: &[&Utf8Path]) -> String {
    let mut bytes = Vec::new();
    for product in products {
        bytes.extend_from_slice(product.as_str().as_bytes());
        bytes.push(0);
    }
    cabin_core::hash::hash_reader(bytes.as_slice()).expect("reading a slice cannot fail")
}
