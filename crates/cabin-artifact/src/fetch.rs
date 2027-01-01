use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use atomic_write_file::AtomicWriteFile;
use cabin_core::{PackageName, UpstreamProvenance};
use vstd::prelude::*;

use crate::cache::{ArtifactCache, extraction_marker_path, upstream_archive_path};
use crate::error::ArtifactError;
use crate::extract::{self, SafeExtractOptions};
use crate::recipe::{Recipe, RecipeError};

/// What to materialize into the cache.
#[derive(Debug, Clone)]
pub struct FetchPlan {
    pub entries: Vec<FetchEntry>,
}

/// One package the caller wants in the cache.  Built from a resolved
/// package + the index entry's `source` and `checksum`.
#[derive(Debug, Clone)]
pub struct FetchEntry {
    pub name: PackageName,
    pub version: semver::Version,
    /// Digest carried in the index/lockfile, already parsed at
    /// those boundaries.
    pub checksum: cabin_core::Checksum,
    /// Where the archive lives at fetch time.  Local file index sources
    /// hand in a [`FetchSource::LocalArchive`]; the HTTP index source
    /// hands in a [`FetchSource::Remote`] that downloads it.
    pub source: FetchSource,
    /// `Some` when the archive is a recipe: how the upstream archive
    /// its manifest pins is obtained, to rebuild the source tree from.
    pub upstream: Option<UpstreamFetch>,
}

/// Downloads the upstream archive a recipe pins into a file.  The
/// caller checks the file against the pin afterwards.
pub type DownloadUpstream = dyn Fn(&UpstreamProvenance, &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>>
    + Send
    + Sync;

/// Where a recipe's upstream archive comes from when the cache lacks
/// it.  The recipe's manifest names the archive and its SHA-256, which
/// the bytes from either place must hash to.
#[derive(Clone)]
pub struct UpstreamFetch {
    /// The root of the file registry the recipe came from, which may
    /// carry the archive as `upstream/sha256/<hex>.<format>`.  Read
    /// before the network, and under the rule of
    /// [`FetchSource::LocalArchive`]: only a regular file inside the
    /// root, reached without a symlink.
    pub registry: Option<PathBuf>,
    /// The download, or `None` when the run may not use the network.
    pub download: Option<Arc<DownloadUpstream>>,
}

impl std::fmt::Debug for UpstreamFetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpstreamFetch")
            .field("registry", &self.registry)
            .field("download", &self.download.is_some())
            .finish()
    }
}

/// Opens a remote archive's bytes as a stream.
pub type OpenArchive =
    dyn Fn() -> Result<Box<dyn Read>, Box<dyn std::error::Error + Send + Sync>> + Send + Sync;

/// Where to read archive bytes from. `cabin-artifact` stays
/// HTTP-free: callers supply the download as a
/// [`FetchSource::Remote`] opener.
#[derive(Clone)]
pub enum FetchSource {
    /// An archive a local file index names: `path` as the index
    /// resolved it, and the `root` directory the index was opened at.
    /// The path is read only when it names a regular file inside
    /// `root`, reached without a symlink.
    LocalArchive { root: PathBuf, path: PathBuf },
    /// An archive fetched on demand (an HTTP download).  The opener is
    /// called only when the cache lacks the archive, and its stream is
    /// copied to the cache as it is read, never held in memory whole.
    Remote(Arc<OpenArchive>),
}

impl std::fmt::Debug for FetchSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LocalArchive { root, path } => f
                .debug_struct("LocalArchive")
                .field("root", root)
                .field("path", path)
                .finish(),
            Self::Remote(_) => f.write_str("Remote"),
        }
    }
}

/// Caller-controlled knobs that change how `fetch` interacts with the
/// cache.
#[derive(Debug, Clone, Copy, Default)]
pub struct FetchOptions {
    /// `--frozen`: do not populate the cache.  If a required archive or
    /// extracted source tree is not already cached and valid, fail with
    /// [`ArtifactError::FrozenCacheMiss`].
    pub frozen: bool,
    /// Also keep the upstream archive of every recipe in the cache and
    /// report it ([`FetchedPackage::upstream_archive`]), for a caller
    /// that copies it.  A build needs only the rebuilt tree, which
    /// outlives the archive in the cache.
    pub upstream_archives: bool,
    /// Fetch one package at a time: for a caller that is itself one of
    /// several fetching at once, which share the network.
    pub beside_others: bool,
}

/// Fetch result, carrying the materialized cache locations.
#[derive(Debug, Clone)]
pub struct FetchResult {
    pub packages: Vec<FetchedPackage>,
}

/// One fully-materialized package: archive verified, source extracted
/// or rebuilt from the recipe, `cabin.toml` validated.
#[derive(Debug, Clone)]
pub struct FetchedPackage {
    pub name: PackageName,
    pub version: semver::Version,
    pub checksum: cabin_core::Checksum,
    pub archive_path: PathBuf,
    pub source_dir: PathBuf,
    /// A recipe's upstream archive, when
    /// [`FetchOptions::upstream_archives`] asked for it.
    pub upstream_archive: Option<UpstreamArchive>,
    /// The `[package] license` its own manifest declares.  An index
    /// entry's `license` is its current revision's, so this is the
    /// only record of a superseded revision's.
    pub license: Option<cabin_core::LicenseExpression>,
}

/// A recipe's upstream archive in the cache.
#[derive(Debug, Clone)]
pub struct UpstreamArchive {
    pub path: PathBuf,
    /// Its path below the cache root, which is also where a file
    /// registry carries it below its own root.
    pub relative: PathBuf,
    /// The SHA-256 the recipe pins, which the file hashed to.
    pub hex: String,
}

/// Materialize every entry in `plan` into the cache, observing
/// `options`, up to [`UPSTREAM_DOWNLOADS_PER_HOST`] of them at once
/// unless [`FetchOptions::beside_others`] is set.
/// One that fails beside others is tried again alone, unless its bytes
/// were wrong.
///
/// # Errors
/// Returns an [`ArtifactError`] for the first entry that fails to
/// materialize: [`ArtifactError::FrozenCacheMiss`] when `options.frozen`
/// is set and the archive or extracted tree is not already cached and
/// valid; [`ArtifactError::MissingArchive`] when a
/// [`FetchSource::LocalArchive`] path is not a regular file inside its
/// root; [`ArtifactError::Download`] when a [`FetchSource::Remote`]
/// cannot be opened or its stream fails;
/// [`ArtifactError::ChecksumMismatch`] when fetched bytes do not hash to
/// the expected digest; [`ArtifactError::Io`] for filesystem failures;
/// any extraction error from [`crate::safe_extract_zip`] (such as
/// [`ArtifactError::UnsafeArchiveEntry`]); and the validation errors
/// [`ArtifactError::MissingArchiveManifest`],
/// [`ArtifactError::ManifestMismatch`], or [`ArtifactError::Manifest`].
#[tracing::instrument(name = "fetch_artifacts", level = "info", skip_all, fields(packages = plan.entries.len()))]
pub fn fetch(
    plan: &FetchPlan,
    cache: &ArtifactCache,
    options: FetchOptions,
) -> Result<FetchResult, ArtifactError> {
    let one = |entry: &FetchEntry| fetch_one(entry, cache, options);
    let taken = taken_at_once(plan.entries.len(), options.beside_others);
    let mut beside = side_by_side(&plan.entries[..taken], one).into_iter();
    let packages = plan
        .entries
        .iter()
        .map(|entry| settled(beside.next().flatten(), wrong_bytes, || one(entry)))
        .collect::<Result<_, _>>()?;
    Ok(FetchResult { packages })
}

verus! {

/// How many of `entries` are first tried side by side: all, but for a
/// single one, which has nothing to run beside and so gets one try, and
/// none in a fetch that itself runs `beside_others`.
fn taken_at_once(entries: usize, beside_others: bool) -> (taken: usize)
    ensures
        entries == 1 || beside_others ==> taken == 0,
        entries != 1 && !beside_others ==> taken == entries,
{
    if entries == 1 || beside_others {
        0
    } else {
        entries
    }
}

/// How many threads take `items` beside the calling one, so that no more
/// than [`UPSTREAM_DOWNLOADS_PER_HOST`] do and none is without an item.
fn helpers(items: usize) -> (count: usize)
    ensures
        count < UPSTREAM_DOWNLOADS_PER_HOST,
        count < items || count == 0,
        count + 1 == UPSTREAM_DOWNLOADS_PER_HOST || count + 1 >= items,
{
    if items < UPSTREAM_DOWNLOADS_PER_HOST {
        items.saturating_sub(1)
    } else {
        UPSTREAM_DOWNLOADS_PER_HOST - 1
    }
}

/// What an entry gives in the end.  `beside`, what it gave beside the
/// others, stands if it is a success or an error that `stands` names.
/// Entries at once share the network, the disk and the process's limits,
/// but each has its own time limits, so the entry can fail there and not
/// `alone`, which decides every other case.
fn settled<R, E>(
    beside: Option<Result<R, E>>,
    stands: impl Fn(&E) -> bool,
    alone: impl FnOnce() -> Result<R, E>,
) -> (given: Result<R, E>)
    requires
        beside matches Some(Err(error)) ==> stands.requires((&error,)),
        alone.requires(()),
    ensures
        match beside {
            Some(Ok(_)) => Some(given) == beside,
            Some(Err(error)) => {
                ||| stands.ensures((&error,), true) && Some(given) == beside
                ||| stands.ensures((&error,), false) && alone.ensures((), given)
            },
            None => alone.ensures((), given),
        },
{
    match beside {
        Some(Ok(fetched)) => Ok(fetched),
        Some(Err(error)) => if stands(&error) {
            Err(error)
        } else {
            alone()
        },
        None => alone(),
    }
}

} // verus!

/// Whether an entry failed because its registry or its upstream served
/// wrong bytes, for which it is not tried again.
///
/// Verus does not check this: an [`ArtifactError`] can hold an
/// `io::Error` and a boxed error, of which it has no model.
/// `only_wrong_bytes_are_not_asked_for_again` covers both errors.
fn wrong_bytes(error: &ArtifactError) -> bool {
    matches!(
        error,
        ArtifactError::ChecksumMismatch { .. } | ArtifactError::UpstreamChecksumMismatch { .. }
    )
}

/// What `one` gives for each of `items`, of which it takes up to
/// [`UPSTREAM_DOWNLOADS_PER_HOST`] at once, since all may come from one
/// host.  Once it fails, no other item is begun, and those left are
/// `None`.  That saves work, and [`settled`] fetches each of them alone.
///
/// Verus has no model of scoped threads.  This assumes that the counter
/// gives each index once and that the scope joins every helper;
/// `packages_are_fetched_at_once_and_listed_in_plan_order` covers which
/// item gets what, and `nothing_is_begun_after_a_failure` the end.
///
/// The trace capture is scoped to this thread, so each helper is handed
/// its dispatcher.
fn side_by_side<T: Sync, R: Send + Sync, E: Send + Sync>(
    items: &[T],
    one: impl Fn(&T) -> Result<R, E> + Sync,
) -> Vec<Option<Result<R, E>>> {
    let done: Vec<OnceLock<Result<R, E>>> = items.iter().map(|_| OnceLock::new()).collect();
    let next = AtomicUsize::new(0);
    let work = || {
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else { break };
            let result = one(item);
            if result.is_err() {
                next.store(items.len(), Ordering::Relaxed);
            }
            drop(done[index].set(result));
        }
    };
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    std::thread::scope(|scope| {
        for _ in 0..helpers(items.len()) {
            // The others do the work of a helper that cannot start.
            drop(
                std::thread::Builder::new()
                    .spawn_scoped(scope, || tracing::dispatcher::with_default(&dispatch, work)),
            );
        }
        work();
    });
    done.into_iter().map(OnceLock::into_inner).collect()
}

#[tracing::instrument(level = "debug", skip_all, fields(package = %entry.name))]
fn fetch_one(
    entry: &FetchEntry,
    cache: &ArtifactCache,
    options: FetchOptions,
) -> Result<FetchedPackage, ArtifactError> {
    let hex = entry.checksum.hex();
    let archive_path = cache.archive_path(hex);
    cache.check_links(&archive_path)?;
    ensure_archive(entry, &archive_path, hex, options.frozen)?;
    let mut upstream_archive = None;
    let (source_dir, license) = match &entry.upstream {
        None => {
            let source_dir = cache.source_dir(hex);
            cache.check_links(&source_dir)?;
            let package = ensure_source(entry, &source_dir, options.frozen, |dest| {
                extract::extract_zip(&archive_path, dest)
            })?;
            // A lockfile pins the archive's bytes and not what an index
            // calls them, so the bytes decide: only a recipe declares
            // `upstream`, cached or not, and `rebuild_recipe` refuses an
            // archive holding anything a recipe does not.
            if package.upstream.is_some() {
                return Err(ArtifactError::RecipeAsArchive {
                    name: entry.name.as_str().to_owned(),
                    version: entry.version.to_string(),
                });
            }
            (source_dir, package.license)
        }
        Some(upstream) => {
            let source_dir = cache.recipe_dir(hex);
            cache.check_links(&source_dir)?;
            let package = ensure_source(entry, &source_dir, options.frozen, |dest| {
                rebuild_recipe(entry, upstream, cache, &archive_path, dest)
            })?;
            if options.upstream_archives
                && let Some(pinned) = &package.upstream
            {
                upstream_archive = Some(UpstreamArchive {
                    path: ensure_upstream(entry, upstream, cache, pinned, options.frozen)?,
                    relative: upstream_archive_path(pinned),
                    hex: pinned.checksum().hex().to_owned(),
                });
            }
            (source_dir, package.license)
        }
    };

    Ok(FetchedPackage {
        name: entry.name.clone(),
        version: entry.version.clone(),
        checksum: entry.checksum.clone(),
        archive_path,
        source_dir,
        upstream_archive,
        license,
    })
}

/// Build the [`ArtifactError::FrozenCacheMiss`] for `entry`, raised when
/// frozen mode finds no already-correct cache entry to reuse.
fn frozen_cache_miss(entry: &FetchEntry) -> ArtifactError {
    ArtifactError::FrozenCacheMiss {
        name: entry.name.as_str().to_owned(),
        version: entry.version.to_string(),
    }
}

fn download_error(
    entry: &FetchEntry,
    source: Box<dyn std::error::Error + Send + Sync>,
) -> ArtifactError {
    ArtifactError::Download {
        name: entry.name.as_str().to_owned(),
        version: entry.version.to_string(),
        source,
    }
}

/// Make sure the cache archive file exists and matches `expected_hex`.
///
/// Behavior:
/// - if the archive is already present and hashes correctly, reuse it;
/// - otherwise (missing, wrong hash, or corrupt) and not frozen,
///   read the archive from [`FetchSource`] while hashing, and fail
///   if the bytes don't match `expected_hex`;
/// - in frozen mode, refuse to populate; only an already-correct
///   cache entry is acceptable.
#[tracing::instrument(level = "debug", skip_all, fields(hit = tracing::field::Empty))]
fn ensure_archive(
    entry: &FetchEntry,
    archive_path: &Path,
    expected_hex: &str,
    frozen: bool,
) -> Result<(), ArtifactError> {
    let cached = || -> Result<bool, ArtifactError> {
        Ok(archive_path.is_file() && hash_file(archive_path)? == expected_hex)
    };
    if cached()? {
        tracing::Span::current().record("hit", 1);
        return Ok(());
    }
    if frozen {
        return Err(frozen_cache_miss(entry));
    }
    // One downloads an archive that several miss at once, and the
    // others take it.
    static UNLOCKED: Mutex<()> = Mutex::new(());
    let _turn = take_turn(archive_path, &UNLOCKED)?;
    if cached()? {
        tracing::Span::current().record("hit", 1);
        return Ok(());
    }

    let src: Box<dyn Read + '_> = match &entry.source {
        FetchSource::LocalArchive { root, path } => {
            Box::new(open_local_archive(entry, root, path)?)
        }
        FetchSource::Remote(open) => open().map_err(|source| download_error(entry, source))?,
    };

    if let Some(parent) = archive_path.parent() {
        fs::create_dir_all(parent).map_err(|source| ArtifactError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    tracing::Span::current().record("hit", 0);
    populate_archive(entry, src, archive_path, expected_hex)
}

/// Open the archive a local index names, refusing every path that does
/// not lead, without a symlink, to a regular file inside the index's
/// `root`.
///
/// The index is untrusted input: its `source.path` may be absolute,
/// climb with `..`, or pass through a symlink.  The loader joins it onto
/// a directory under `root`, so it is checked lexically first - `..`
/// may climb only back to `root` - and only then are the components
/// below `root` examined, each with `symlink_metadata`.  Resolving the
/// path on disk instead would consult whatever it names outside the
/// root on the way (macOS even resolves `file/..`), as would following
/// a symlink, so either would let the outcome reveal whether an outside
/// path exists.  Every refusal, a missing file included, is the same
/// [`ArtifactError::MissingArchive`], and the metadata check precedes
/// the open so a FIFO cannot block it.
fn open_local_archive(entry: &FetchEntry, root: &Path, path: &Path) -> Result<File, ArtifactError> {
    let missing = || ArtifactError::MissingArchive {
        name: entry.name.as_str().to_owned(),
        version: entry.version.to_string(),
        path: path.to_path_buf(),
    };
    let mut names = Vec::new();
    for component in path.strip_prefix(root).map_err(|_| missing())?.components() {
        match component {
            Component::Normal(name) => {
                // Windows reads some names as something else: `C:x` as a
                // drive-relative path that `push` would put in place of
                // the whole path, `NUL.zip` as a device, and `pad ` as
                // `pad` in a final component only.
                if name
                    .to_str()
                    .is_none_or(|name| cabin_fs::path::component_portability(name).is_some())
                {
                    return Err(missing());
                }
                names.push(name);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                names.pop().ok_or_else(missing)?;
            }
            _ => return Err(missing()),
        }
    }
    let mut inside = root.to_path_buf();
    let mut is_file = false;
    for name in names {
        inside.push(name);
        let file_type = fs::symlink_metadata(&inside)
            .map_err(|_| missing())?
            .file_type();
        if file_type.is_symlink() {
            return Err(missing());
        }
        is_file = file_type.is_file();
    }
    if !is_file {
        return Err(missing());
    }
    File::open(&inside).map_err(|_| missing())
}

/// Stream the entry's bytes into a staging file this call alone
/// owns - a randomly named sibling of `final_target` - hashing them
/// as they are written, and rename it into place only when the digest
/// matches.  The staging file has no predictable path, so a second
/// Cabin process populating the same entry (one whose index lies about
/// the digest, say) can neither truncate nor swap the bytes this call
/// verified before they are promoted; a mismatch discards the staging
/// file.
fn populate_archive(
    entry: &FetchEntry,
    mut src: impl Read,
    final_target: &Path,
    expected_hex: &str,
) -> Result<(), ArtifactError> {
    let io_error = |source| ArtifactError::Io {
        path: final_target.to_path_buf(),
        source,
    };
    let mut staged = AtomicWriteFile::open(final_target).map_err(io_error)?;
    // A mid-stream failure is blamed on the likelier side: the network
    // for a download, and for an opened local source the cache target
    // being written.
    let actual =
        cabin_core::hash::hash_copy(&mut src, &mut staged).map_err(|source| {
            match entry.source {
                FetchSource::Remote(_) => download_error(entry, source.into()),
                FetchSource::LocalArchive { .. } => io_error(source),
            }
        })?;

    if actual != expected_hex {
        let _ = staged.discard();
        return Err(ArtifactError::ChecksumMismatch {
            name: entry.name.as_str().to_owned(),
            version: entry.version.to_string(),
            expected: expected_hex.to_owned(),
        });
    }
    staged.commit().map_err(io_error)
}

/// Rebuild the recipe archived at `archive_path` into `dest`.  The
/// recipe's own files are extracted beside `dest` for as long as that
/// takes.
fn rebuild_recipe(
    entry: &FetchEntry,
    fetch: &UpstreamFetch,
    cache: &ArtifactCache,
    archive_path: &Path,
    dest: &Path,
) -> Result<(), ArtifactError> {
    let mut recipe_dir: OsString = dest.as_os_str().to_owned();
    recipe_dir.push(".recipe");
    let recipe_dir = PathBuf::from(recipe_dir);
    // Verus has no model of these errors;
    // `fetch_names_the_package_whose_manifest_does_not_load` covers both.
    let failed = |source| match source {
        RecipeError::Manifest { source, .. } => {
            ArtifactError::manifest(&entry.name, &entry.version, *source)
        }
        source => ArtifactError::Recipe {
            name: entry.name.as_str().to_owned(),
            version: entry.version.to_string(),
            source,
        },
    };
    let rebuilt = fs::create_dir_all(&recipe_dir)
        .map_err(|source| ArtifactError::Io {
            path: recipe_dir.clone(),
            source,
        })
        .and_then(|()| {
            // As for the upstream archive: the recipe's files are the
            // same on a filesystem that ignores case.
            extract::safe_extract_zip(
                archive_path,
                &recipe_dir,
                SafeExtractOptions {
                    skip_case_collisions: true,
                    ..SafeExtractOptions::default()
                },
            )
        })
        .and_then(|()| {
            let recipe = Recipe::load(&recipe_dir).map_err(failed)?;
            if let Some(file) = recipe.foreign(&extract::zip_file_names(archive_path)?) {
                return Err(failed(RecipeError::ForeignFile(file.to_owned())));
            }
            let upstream_archive = ensure_upstream(entry, fetch, cache, recipe.upstream(), false)?;
            recipe.rebuild(&upstream_archive, dest).map_err(failed)
        });
    let _ = fs::remove_dir_all(&recipe_dir);
    rebuilt
}

/// The upstream archive `upstream` pins, in the cache: the cached file
/// when it hashes to the pin, and otherwise - unless the run is
/// `frozen` - one staged from `fetch` in a directory of this call alone
/// and moved into the cache only once it hashes to the pin.
fn ensure_upstream(
    entry: &FetchEntry,
    fetch: &UpstreamFetch,
    cache: &ArtifactCache,
    upstream: &UpstreamProvenance,
    frozen: bool,
) -> Result<PathBuf, ArtifactError> {
    let cached = cache.upstream_path(upstream);
    cache.check_links(&cached)?;
    if upstream_cached(&cached, upstream)? {
        return Ok(cached);
    }
    if frozen {
        return Err(frozen_cache_miss(entry));
    }
    // One downloads an archive that several recipes miss at once, and
    // the others take it.
    let _turn = take_turn(&cached, &UPSTREAM_UNLOCKED)?;
    if upstream_cached(&cached, upstream)? {
        return Ok(cached);
    }
    fill_upstream(&entry.name, &entry.version, upstream, &cached, |staging| {
        stage_upstream(entry, fetch, upstream, staging)
    })?;
    Ok(cached)
}

/// [`take_turn`]'s in-process turn for an upstream archive.
static UPSTREAM_UNLOCKED: Mutex<()> = Mutex::new(());

/// Whether `cached` holds the archive `upstream` pins.
fn upstream_cached(cached: &Path, upstream: &UpstreamProvenance) -> Result<bool, ArtifactError> {
    Ok(cached.is_file() && hash_file(cached)? == upstream.checksum().hex())
}

/// Have `stage` write the archive `upstream` pins, for the package
/// `name` `version`, into a directory of this call alone, and move it
/// to `cached` only once it hashes to the pin.
fn fill_upstream(
    name: &PackageName,
    version: &semver::Version,
    upstream: &UpstreamProvenance,
    cached: &Path,
    stage: impl FnOnce(&Path) -> Result<(), ArtifactError>,
) -> Result<(), ArtifactError> {
    let io_error = |source| ArtifactError::Io {
        path: cached.to_path_buf(),
        source,
    };
    let parent = cached.parent().unwrap_or(cached);
    fs::create_dir_all(parent).map_err(io_error)?;
    // Created exclusively and removed when dropped: processes that
    // share a cache, and in containers a process id, never stage into
    // one file.
    let scratch = tempfile::tempdir_in(parent).map_err(io_error)?;
    let staging = scratch.path().join("archive");
    stage(&staging)?;
    let hex = upstream.checksum().hex();
    if hash_file(&staging)? != hex {
        return Err(ArtifactError::UpstreamChecksumMismatch {
            name: name.as_str().to_owned(),
            version: version.to_string(),
            url: upstream.url().as_str().to_owned(),
            expected: hex.to_owned(),
        });
    }
    fs::rename(&staging, cached).map_err(io_error)
}

/// How many upstream archives [`fetch_upstreams`] downloads at once.
pub const UPSTREAM_DOWNLOADS: usize = 8;

verus! {

/// How many of them from one host, by the URLs the manifests declare,
/// and how many packages [`fetch`] materializes at once.
pub const UPSTREAM_DOWNLOADS_PER_HOST: usize = 4;

} // verus!

/// A package and the upstream archive its manifest pins.
#[derive(Debug, Clone, Copy)]
pub struct PinnedUpstream<'a> {
    pub name: &'a PackageName,
    pub version: &'a semver::Version,
    pub upstream: &'a UpstreamProvenance,
}

/// What became of one upstream archive [`fetch_upstreams`] was asked
/// for.
#[derive(Debug)]
pub struct UpstreamOutcome {
    /// The packages that declare the archive's URL and pin, by their
    /// positions in the call, ascending.
    pub packages: Vec<usize>,
    /// How many bytes were downloaded, or `None` when the cache held
    /// the archive.  An error that names a package names the first of
    /// `packages`.
    pub result: Result<Option<u64>, ArtifactError>,
}

/// Put the upstream archive of every package of `packages` in the
/// cache, where the build that rebuilds its recipe reads it, and say
/// what became of each, in the order of the first package that pins it.
///
/// An archive the cache holds when the call first looks for it is left
/// there, and so is one that a single URL of the call pins and another
/// process puts there before its download's turn.
/// Every other is downloaded with `download`, once for all the
/// packages that declare its URL and cache entry: `download` is called
/// for each of two URLs that pin the same bytes, so that each is seen
/// to serve them.  At most [`UPSTREAM_DOWNLOADS`] download at once, and
/// [`UPSTREAM_DOWNLOADS_PER_HOST`] of them from one declared host; what
/// `download` asks besides, such as a mirror, is not counted.  One that
/// fails stops none of the others, and nothing here asks for it again:
/// which failures are worth a retry is `download`'s to know, and bytes
/// that miss the pin never are.
///
/// Without `download`, the run may not use the network, and an archive
/// the cache lacks is [`ArtifactError::UpstreamUnavailable`].
pub fn fetch_upstreams(
    packages: &[PinnedUpstream<'_>],
    cache: &ArtifactCache,
    download: Option<&DownloadUpstream>,
) -> Vec<UpstreamOutcome> {
    let mut requests: Vec<Vec<usize>> = Vec::new();
    let mut seen = std::collections::BTreeMap::new();
    // How many requests fill each cache entry: one for each URL that
    // pins its bytes.
    let mut urls = std::collections::BTreeMap::<_, usize>::new();
    for (index, package) in packages.iter().enumerate() {
        let entry = cache.upstream_path(package.upstream);
        let key = (package.upstream.url().as_str(), entry.clone());
        let request = *seen.entry(key).or_insert(requests.len());
        if request == requests.len() {
            requests.push(Vec::new());
            *urls.entry(entry).or_default() += 1;
        }
        requests[request].push(index);
    }
    let first = |request: usize| &packages[requests[request][0]];
    let fill = |request: usize| -> Result<Option<u64>, ArtifactError> {
        let PinnedUpstream {
            name,
            version,
            upstream,
        } = *first(request);
        let Some(download) = download else {
            return Err(ArtifactError::UpstreamUnavailable {
                name: name.as_str().to_owned(),
                version: version.to_string(),
                url: upstream.url().as_str().to_owned(),
            });
        };
        let cached = cache.upstream_path(upstream);
        // Two URLs that pin the same bytes fill one entry in turn, and
        // both are asked.  An entry with one URL is taken when a
        // process sharing the cache filled it meanwhile.
        let _turn = take_turn(&cached, &UPSTREAM_UNLOCKED)?;
        if urls[&cached] == 1 && upstream_cached(&cached, upstream)? {
            return Ok(None);
        }
        fill_upstream(name, version, upstream, &cached, |staging| {
            download(upstream, staging).map_err(|source| ArtifactError::UpstreamDownload {
                name: name.as_str().to_owned(),
                version: version.to_string(),
                source,
            })
        })?;
        let size = fs::metadata(&cached).map_err(|source| ArtifactError::Io {
            path: cached.clone(),
            source,
        })?;
        Ok(Some(size.len()))
    };

    // Each host's downloads are dealt into as many lanes as it may have
    // at once, and a lane downloads one archive at a time.
    let mut lanes = std::collections::BTreeMap::<_, Vec<usize>>::new();
    let mut dealt = std::collections::BTreeMap::<_, usize>::new();
    let mut results = Vec::with_capacity(requests.len());
    // Whether the cache held each entry when the call first looked: the
    // answer for every URL that pins it, so that a process sharing the
    // cache cannot have one of them asked and another not.
    let mut held = std::collections::BTreeMap::new();
    for request in 0..requests.len() {
        let upstream = first(request).upstream;
        let entry = cache.upstream_path(upstream);
        let cached = match held.get(&entry).copied() {
            Some(cached) => Ok(cached),
            None => cache
                .check_links(&entry)
                .and_then(|()| upstream_cached(&entry, upstream))
                .inspect(|cached| {
                    held.insert(entry.clone(), *cached);
                }),
        };
        if matches!(cached, Ok(false)) {
            let host = upstream.url().host_str();
            let lane = dealt.entry(host).or_default();
            lanes
                .entry((host, *lane % UPSTREAM_DOWNLOADS_PER_HOST))
                .or_default()
                .push(request);
            *lane += 1;
        }
        // What its lane makes of a request replaces this.
        results.push(cached.map(|_| None));
    }
    for (request, result) in run_lanes(lanes.into_values().collect(), fill) {
        results[request] = result;
    }
    requests
        .into_iter()
        .zip(results)
        .map(|(packages, result)| UpstreamOutcome { packages, result })
        .collect()
}

/// Run the requests of `lanes` through `fill`, up to
/// [`UPSTREAM_DOWNLOADS`] lanes at once and each lane one at a time.
fn run_lanes<T: Send>(lanes: Vec<Vec<usize>>, fill: impl Fn(usize) -> T + Sync) -> Vec<(usize, T)> {
    let workers = UPSTREAM_DOWNLOADS.min(lanes.len());
    let lanes = Mutex::new(lanes);
    let take = || lanes.lock().unwrap_or_else(PoisonError::into_inner).pop();
    let done = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some(lane) = take() {
                    for request in lane {
                        let result = fill(request);
                        done.lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((request, result));
                    }
                }
            });
        }
    });
    done.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// Write the upstream archive to `staging`: the file registry's copy
/// when it carries one, a download otherwise.
fn stage_upstream(
    entry: &FetchEntry,
    fetch: &UpstreamFetch,
    upstream: &UpstreamProvenance,
    staging: &Path,
) -> Result<(), ArtifactError> {
    let carried = fetch.registry.as_ref().and_then(|root| {
        open_local_archive(entry, root, &root.join(upstream_archive_path(upstream))).ok()
    });
    if let Some(mut carried) = carried {
        return File::create(staging)
            .and_then(|mut staged| std::io::copy(&mut carried, &mut staged))
            .map(drop)
            .map_err(|source| ArtifactError::Io {
                path: staging.to_path_buf(),
                source,
            });
    }
    let Some(download) = &fetch.download else {
        return Err(ArtifactError::UpstreamUnavailable {
            name: entry.name.as_str().to_owned(),
            version: entry.version.to_string(),
            url: upstream.url().as_str().to_owned(),
        });
    };
    download(upstream, staging).map_err(|source| ArtifactError::UpstreamDownload {
        name: entry.name.as_str().to_owned(),
        version: entry.version.to_string(),
        source,
    })
}

/// Make sure `source_dir` holds the entry's source tree: reused when
/// its marker and manifest check out, and otherwise built by `build`
/// in a sibling directory that takes its place only once it validates.
#[tracing::instrument(level = "debug", skip_all, fields(hit = tracing::field::Empty))]
fn ensure_source(
    entry: &FetchEntry,
    source_dir: &Path,
    frozen: bool,
    build: impl FnOnce(&Path) -> Result<(), ArtifactError>,
) -> Result<cabin_core::Package, ArtifactError> {
    let marker = extraction_marker_path(source_dir);
    let cached = || {
        marker
            .is_file()
            .then(|| extract::validate_extracted(source_dir, &entry.name, &entry.version).ok())
            .flatten()
    };
    if let Some(package) = cached() {
        tracing::Span::current().record("hit", 1);
        return Ok(package);
    }
    tracing::Span::current().record("hit", 0);
    if frozen {
        return Err(frozen_cache_miss(entry));
    }
    // Builds of one entry take turns, and a later one takes what an
    // earlier one built.
    static UNLOCKED: Mutex<()> = Mutex::new(());
    let _turn = take_turn(source_dir, &UNLOCKED)?;
    if let Some(package) = cached() {
        tracing::Span::current().record("hit", 1);
        return Ok(package);
    }

    // Extract and validate in a sibling `<entry>.partial.*` directory
    // reserved for this call alone and removed when dropped, renamed
    // into place only on success: a hostile archive rejected
    // mid-extraction (or a crash) never leaves a partial tree at the
    // final path, builds that do not take turns never write into one
    // tree, and one that fails leaves the tree there for whoever is
    // using it.
    let stale = source_dir.exists();
    let parent = source_dir.parent().unwrap_or(source_dir);
    let mut prefix = source_dir.file_name().unwrap_or_default().to_owned();
    prefix.push(".partial.");
    let scratch = tempfile::Builder::new()
        .prefix(&prefix)
        .tempdir_in(parent)
        .map_err(|source| ArtifactError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    let package = build(scratch.path())
        .and_then(|()| extract::validate_extracted(scratch.path(), &entry.name, &entry.version))?;
    // Without file locks, another process may have completed the entry
    // meanwhile, and may be using it.
    if let Some(package) = cached() {
        return Ok(package);
    }
    if stale {
        // Drop a stale marker first so a crash before the new one is
        // written can never leave the previous run's "complete" flag
        // pointing at a freshly re-extracted (or in-progress) tree.
        if marker.exists() {
            fs::remove_file(&marker).map_err(|source| ArtifactError::Io {
                path: marker.clone(),
                source,
            })?;
        }
        fs::remove_dir_all(source_dir).map_err(|source| ArtifactError::Io {
            path: source_dir.to_path_buf(),
            source,
        })?;
    }
    // A failure - including a build on a file system without file locks
    // having populated `source_dir` first, which makes the rename onto
    // a non-empty directory fail - drops the scratch, and surfaces the
    // error rather than adopting a tree this call did not build.  The
    // cache is content-addressed, so a re-run finds the winner's
    // now-valid entry on its cache-hit check.
    fs::rename(scratch.path(), source_dir).map_err(|source| ArtifactError::Io {
        path: source_dir.to_path_buf(),
        source,
    })?;
    let _ = scratch.keep();
    // Write the marker only after the validated tree is renamed
    // into place.  A crash before this write leaves the marker
    // absent, so the next run treats the directory as interrupted
    // and re-extracts.
    File::create(&marker).map_err(|source| ArtifactError::Io {
        path: marker.clone(),
        source,
    })?;
    Ok(package)
}

/// Wait for the turn to fill the cache entry `path`, held until the
/// returned guards drop, against the threads and processes sharing the
/// cache; on a file system that cannot lock, against this process's
/// threads alone, through `unlocked`: one for each kind of entry, since
/// a source tree's turn is held while its recipe's upstream archive
/// takes one.
fn take_turn(
    path: &Path,
    unlocked: &'static Mutex<()>,
) -> Result<(Option<File>, Option<MutexGuard<'static, ()>>), ArtifactError> {
    let turn = lock_beside(path)?;
    let unlocked = turn
        .is_none()
        .then(|| unlocked.lock().unwrap_or_else(PoisonError::into_inner));
    Ok((turn, unlocked))
}

/// Lock `<entry>.lock` exclusively until the returned file is dropped,
/// waiting for a thread or process that holds it.  The file is never
/// removed: one removed while another waits on it would let a third
/// lock a new file at the same path.  On a file system without file
/// locks nothing is held.
fn lock_beside(entry: &Path) -> Result<Option<File>, ArtifactError> {
    let mut path: OsString = entry.as_os_str().to_owned();
    path.push(".lock");
    let path = PathBuf::from(path);
    let io_error = |source| ArtifactError::Io {
        path: path.clone(),
        source,
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io_error)?;
    }
    let file = cabin_fs::open_lock_file(&path).map_err(io_error)?;
    match file.lock() {
        Ok(()) => Ok(Some(file)),
        Err(err) if cabin_fs::locking_unsupported(&err) => Ok(None),
        Err(source) => Err(io_error(source)),
    }
}

fn hash_file(path: &Path) -> Result<String, ArtifactError> {
    let f = File::open(path).map_err(|source| ArtifactError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    cabin_core::hash::hash_reader(f).map_err(|source| ArtifactError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::fixture::ChildPath;
    use assert_fs::prelude::*;
    use std::assert_matches;
    use std::io::Write;

    fn pkg(name: &str) -> PackageName {
        PackageName::new(name).unwrap()
    }

    fn ver(s: &str) -> semver::Version {
        semver::Version::parse(s).unwrap()
    }

    /// Assemble a tiny `.zip` at the given destination with the given
    /// file contents.  Returns the archive's `sha256` hex digest.
    fn write_archive(archive: &ChildPath, files: &[(&str, &str)]) -> String {
        if let Some(parent) = archive.path().parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let f = File::create(archive.path()).unwrap();
        let mut writer = zip::ZipWriter::new(f);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (rel, body) in files {
            writer.start_file(*rel, options).unwrap();
            writer.write_all(body.as_bytes()).unwrap();
        }
        writer.finish().unwrap().flush().unwrap();
        hash_file(archive.path()).unwrap()
    }

    fn manifest(name: &str, version: &str) -> String {
        format!(
            r#"[package]
name = "{name}"
version = "{version}"
"#
        )
    }

    fn cache_root(dir: &std::path::Path) -> ArtifactCache {
        ArtifactCache::new(dir.join("cache"))
    }

    /// A remote source that serves `bytes` and then fails with `error`
    /// if one is given, counting how often it is opened.
    fn remote(
        bytes: &[u8],
        error: Option<&'static str>,
        opened: &Arc<std::sync::atomic::AtomicUsize>,
    ) -> FetchSource {
        struct Broken(&'static str);
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other(self.0))
            }
        }

        let (bytes, opened) = (bytes.to_vec(), Arc::clone(opened));
        FetchSource::Remote(Arc::new(move || {
            opened.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let served = std::io::Cursor::new(bytes.clone());
            Ok(match error {
                Some(error) => Box::new(served.chain(Broken(error))),
                None => Box::new(served),
            })
        }))
    }

    /// `archive` as a local index rooted at `dir` names it.
    fn local(dir: &TempDir, archive: &ChildPath) -> FetchSource {
        FetchSource::LocalArchive {
            root: dir.path().to_path_buf(),
            path: archive.to_path_buf(),
        }
    }

    #[test]
    fn fetch_copies_archive_into_cache_and_extracts_source() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt-10.2.1.tar.gz");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let cache = cache_root(dir.path());
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: local(&dir, &archive),
                upstream: None,
            }],
        };
        let result = fetch(&plan, &cache, FetchOptions::default()).unwrap();
        assert_eq!(result.packages.len(), 1);
        let pkg_result = &result.packages[0];
        assert_eq!(pkg_result.archive_path, cache.archive_path(&hex));
        assert!(pkg_result.archive_path.is_file());
        assert!(pkg_result.source_dir.join("cabin.toml").is_file());
    }

    /// A concurrent population of the same cache entry whose index
    /// lies about the digest (it serves other bytes under the honest
    /// checksum) can neither corrupt nor remove the honest download:
    /// the honest fetch succeeds and the promoted archive hashes to
    /// the expected digest.
    #[test]
    fn concurrent_hostile_population_cannot_corrupt_the_honest_archive() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/big.zip");
        // Pseudo-random letters, large enough that hashing the archive
        // takes long enough for the hostile loop below to overlap it.
        let body: String = (0..6_000_000u32)
            .map(|i| char::from(b'a' + (i.wrapping_mul(2_654_435_761) >> 27) as u8 % 26))
            .collect();
        let hex = write_archive(
            &archive,
            &[
                ("cabin.toml", &manifest("big", "1.0.0")),
                ("blob.txt", &body),
            ],
        );
        let cache = cache_root(dir.path());
        let archive_path = cache.archive_path(&hex);
        fs::create_dir_all(archive_path.parent().unwrap()).unwrap();
        let entry = |source| FetchEntry {
            name: pkg("big"),
            version: ver("1.0.0"),
            checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
            source,
            upstream: None,
        };
        let honest = entry(local(&dir, &archive));
        let hostile = entry(remote(b"not the archive", None, &Arc::default()));

        let done = AtomicBool::new(false);
        // Rendezvous so the hostile writer is running before the
        // honest copy starts; otherwise the loop could first be
        // scheduled after `done` is set and exercise nothing.
        let started = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                started.wait();
                while !done.load(Ordering::Relaxed) {
                    let _ = ensure_archive(&hostile, &archive_path, &hex, false);
                }
            });
            started.wait();
            let result = ensure_archive(&honest, &archive_path, &hex, false);
            done.store(true, Ordering::Relaxed);
            result.expect("the honest population succeeds");
        });
        assert_eq!(hash_file(&archive_path).unwrap(), hex);
    }

    #[test]
    fn already_cached_archive_is_reused() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt.tar.gz");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let cache = cache_root(dir.path());
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: local(&dir, &archive),
                upstream: None,
            }],
        };
        fetch(&plan, &cache, FetchOptions::default()).unwrap();
        // Move the source archive away - the cached copy must still
        // satisfy a re-run.
        fs::remove_file(archive.path()).unwrap();
        let r2 = fetch(&plan, &cache, FetchOptions::default()).unwrap();
        assert!(r2.packages[0].archive_path.is_file());
    }

    #[test]
    fn a_remote_archive_is_opened_only_when_the_cache_lacks_it() {
        use std::sync::atomic::Ordering;

        let dir = TempDir::new().unwrap();
        let archive = dir.child("served/fmt.zip");
        let manifest = manifest("fmt", "10.2.1");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest), ("a.h", "")]);
        let bytes = fs::read(archive.path()).unwrap();
        let cache = cache_root(dir.path());
        let opened = Arc::default();
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: remote(&bytes, None, &opened),
                upstream: None,
            }],
        };

        let first = fetch(&plan, &cache, FetchOptions::default()).unwrap();
        assert!(first.packages[0].source_dir.join("cabin.toml").is_file());
        fetch(&plan, &cache, FetchOptions::default()).unwrap();

        assert_eq!(opened.load(Ordering::Relaxed), 1);

        // A valid ZIP of the same length and an intact extracted tree
        // still cannot substitute for the pinned archive.
        let cached = &first.packages[0].archive_path;
        let other = dir.child("other.zip");
        write_archive(&other, &[("cabin.toml", &manifest), ("b.h", "")]);
        let replaced = fs::read(other.path()).unwrap();
        assert_eq!(replaced.len(), bytes.len());
        fs::write(cached, &replaced).unwrap();
        let frozen = FetchOptions {
            frozen: true,
            ..FetchOptions::default()
        };
        assert_matches!(
            fetch(&plan, &cache, frozen),
            Err(ArtifactError::FrozenCacheMiss { name, version })
                if name == "fmt" && version == "10.2.1"
        );
        assert_eq!(opened.load(Ordering::Relaxed), 1);
        assert_eq!(fs::read(cached).unwrap(), replaced);

        fetch(&plan, &cache, FetchOptions::default()).unwrap();
        assert_eq!(fs::read(cached).unwrap(), bytes);
        fetch(&plan, &cache, frozen).unwrap();
        assert_eq!(opened.load(Ordering::Relaxed), 2);
    }

    /// A plan of `count` packages, `p0` and on, whose downloads `open`
    /// answers by the package's index.
    fn numbered_plan(
        dir: &TempDir,
        count: usize,
        open: impl Fn(usize, Vec<u8>) -> std::io::Result<Vec<u8>> + Send + Sync + 'static,
    ) -> FetchPlan {
        let open = Arc::new(open);
        let entry = |index| {
            let name = format!("p{index}");
            let archive = dir.child(format!("served/{name}.zip"));
            let hex = write_archive(&archive, &[("cabin.toml", &manifest(&name, "1.0.0"))]);
            let bytes = fs::read(archive.path()).unwrap();
            let open = Arc::clone(&open);
            FetchEntry {
                name: pkg(&name),
                version: ver("1.0.0"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: FetchSource::Remote(Arc::new(move || {
                    Ok(Box::new(std::io::Cursor::new(open(index, bytes.clone())?)))
                })),
                upstream: None,
            }
        };
        FetchPlan {
            entries: (0..count).map(entry).collect(),
        }
    }

    /// Counts the downloads that have started, and lets one wait until
    /// `count` have.
    #[derive(Default)]
    struct Started(Mutex<usize>, std::sync::Condvar);

    impl Started {
        fn add(&self) {
            *self.0.lock().unwrap() += 1;
            self.1.notify_all();
        }

        fn wait_for(&self, count: usize) {
            let limit = std::time::Duration::from_mins(1);
            let started = self.0.lock().unwrap();
            let waited = self
                .1
                .wait_timeout_while(started, limit, |started| *started < count)
                .unwrap()
                .1;
            assert!(!waited.timed_out(), "{count} downloads never overlapped");
        }
    }

    #[test]
    fn packages_are_fetched_at_once_and_listed_in_plan_order() {
        let dir = TempDir::new().unwrap();
        let started = Started::default();
        let running = AtomicUsize::new(0);
        let count = UPSTREAM_DOWNLOADS_PER_HOST + 2;
        let plan = numbered_plan(&dir, count, move |index, bytes| {
            let others = running.fetch_add(1, Ordering::Relaxed);
            assert!(others < UPSTREAM_DOWNLOADS_PER_HOST, "{others} others");
            started.add();
            if index < UPSTREAM_DOWNLOADS_PER_HOST {
                started.wait_for(UPSTREAM_DOWNLOADS_PER_HOST);
                // Time for one too many to begin.
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            running.fetch_sub(1, Ordering::Relaxed);
            Ok(bytes)
        });
        let result = fetch(&plan, &cache_root(dir.path()), FetchOptions::default()).unwrap();
        let names: Vec<_> = result.packages.iter().map(|p| p.name.clone()).collect();
        let planned: Vec<_> = plan.entries.iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, planned);
    }

    /// The downloads that run at once all run out of time.
    #[test]
    fn fetches_that_fail_beside_others_are_tried_again_one_by_one() {
        let dir = TempDir::new().unwrap();
        let count = UPSTREAM_DOWNLOADS_PER_HOST + 2;
        let started = Started::default();
        let asked = AtomicUsize::new(0);
        let alone = Arc::new(Mutex::new(Vec::new()));
        let plan = {
            let alone = Arc::clone(&alone);
            numbered_plan(&dir, count, move |index, bytes| {
                if asked.fetch_add(1, Ordering::Relaxed) < UPSTREAM_DOWNLOADS_PER_HOST {
                    started.add();
                    started.wait_for(UPSTREAM_DOWNLOADS_PER_HOST);
                    return Err(std::io::ErrorKind::TimedOut.into());
                }
                let mut alone = alone.try_lock().expect("another download is running");
                std::thread::sleep(std::time::Duration::from_millis(5));
                alone.push(index);
                Ok(bytes)
            })
        };
        fetch(&plan, &cache_root(dir.path()), FetchOptions::default()).unwrap();
        assert_eq!(*alone.lock().unwrap(), Vec::from_iter(0..count));
    }

    /// A second download would always give the right bytes, of an archive
    /// in the registry and of one upstream.
    #[test]
    fn only_wrong_bytes_are_not_asked_for_again() {
        let fetch_two = |wrong: Option<&'static [u8]>, of_upstream: bool| {
            let dir = TempDir::new().unwrap();
            let asked = Arc::new(AtomicUsize::new(0));
            let serve = {
                let asked = Arc::clone(&asked);
                move |right: &[u8]| match (asked.fetch_add(1, Ordering::Relaxed), wrong) {
                    (0, Some(wrong)) => Ok(wrong.to_vec()),
                    (0, None) => Err(std::io::Error::other("resource unavailable")),
                    _ => Ok(right.to_vec()),
                }
            };
            let plan = if of_upstream {
                let bytes = Arc::new(OnceLock::<Vec<u8>>::new());
                let served = Arc::clone(&bytes);
                let download: Arc<DownloadUpstream> =
                    Arc::new(move |_, dest| Ok(fs::write(dest, serve(served.get().unwrap())?)?));
                let upstream = UpstreamFetch {
                    registry: None,
                    download: Some(download),
                };
                let (mut plan, right, _) = recipe(&dir, upstream);
                bytes.set(right).unwrap();
                plan.entries
                    .extend(numbered_plan(&dir, 1, |_, right| Ok(right)).entries);
                plan
            } else {
                numbered_plan(
                    &dir,
                    2,
                    move |index, right| {
                        if index == 0 { serve(&right) } else { Ok(right) }
                    },
                )
            };
            let result = fetch(&plan, &cache_root(dir.path()), FetchOptions::default());
            (result.map(|_| ()), asked.load(Ordering::Relaxed))
        };
        assert_matches!(
            fetch_two(Some(b"wrong"), false),
            (Err(ArtifactError::ChecksumMismatch { .. }), 1)
        );
        assert_matches!(
            fetch_two(Some(b"wrong"), true),
            (Err(ArtifactError::UpstreamChecksumMismatch { .. }), 1)
        );
        assert_matches!(fetch_two(None, false), (Ok(()), 2));
        assert_matches!(fetch_two(None, true), (Ok(()), 2));
    }

    #[test]
    fn a_failed_fetch_names_the_first_package() {
        let dir = TempDir::new().unwrap();
        let plan = numbered_plan(&dir, 2 * UPSTREAM_DOWNLOADS_PER_HOST, |index, bytes| {
            if index == 0 {
                return Ok(bytes);
            }
            // The later one fails first.
            if index == 1 {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(std::io::Error::other("refused"))
        });
        let error = fetch(&plan, &cache_root(dir.path()), FetchOptions::default()).unwrap_err();
        assert!(error.to_string().contains("`p1"), "{error}");
    }

    #[test]
    fn a_package_with_none_beside_it_is_tried_once() {
        for (packages, beside_others) in [(1, false), (3, true)] {
            let dir = TempDir::new().unwrap();
            let asked = Arc::new(AtomicUsize::new(0));
            let plan = {
                let asked = Arc::clone(&asked);
                numbered_plan(&dir, packages, move |_, _| {
                    asked.fetch_add(1, Ordering::Relaxed);
                    Err(std::io::Error::other("refused"))
                })
            };
            let options = FetchOptions {
                beside_others,
                ..FetchOptions::default()
            };
            fetch(&plan, &cache_root(dir.path()), options).unwrap_err();
            assert_eq!(asked.load(Ordering::Relaxed), 1, "{packages}");
        }
    }

    #[test]
    fn nothing_is_begun_after_a_failure() {
        let started = Started::default();
        let items: Vec<usize> = (0..1000).collect();
        let done = side_by_side(&items, |item| {
            started.add();
            if *item == 0 {
                started.wait_for(2);
                return Err(());
            }
            // The failure is known long before the others are through.
            std::thread::sleep(std::time::Duration::from_millis(10));
            Ok(*item)
        });
        assert_eq!(
            (done[0], done[1], done[999]),
            (Some(Err(())), Some(Ok(1)), None)
        );
    }

    /// A download that dies part-way is an error naming the package,
    /// and neither the archive nor its staging file stays in the cache.
    #[test]
    fn a_remote_stream_that_fails_leaves_nothing_in_the_cache() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("served/fmt.zip");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let cache = cache_root(dir.path());
        let bytes = fs::read(archive.path()).unwrap();
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: remote(&bytes[..bytes.len() / 2], Some("reset"), &Arc::default()),
                upstream: None,
            }],
        };

        let err = fetch(&plan, &cache, FetchOptions::default()).unwrap_err();

        match &err {
            ArtifactError::Download { name, source, .. } => {
                assert_eq!(name, "fmt");
                assert_eq!(source.to_string(), "reset");
            }
            other => panic!("expected Download, got {other:?}"),
        }
        let archives = cache.archive_path(&hex);
        // The download's lock file stays (see `lock_beside`).
        let left: Vec<_> = fs::read_dir(archives.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| !name.to_string_lossy().ends_with(".lock"))
            .collect();
        assert!(left.is_empty(), "left in the cache: {left:?}");
    }

    /// An entry whose archive is cached under another name fails, and
    /// leaves that name's tree for whoever is using it.
    #[test]
    fn a_tree_that_does_not_validate_leaves_the_cached_one() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt.tar.gz");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let cache = cache_root(dir.path());
        let plan = |name: &str| FetchPlan {
            entries: vec![FetchEntry {
                name: pkg(name),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: local(&dir, &archive),
                upstream: None,
            }],
        };
        fetch(&plan("fmt"), &cache, FetchOptions::default()).unwrap();
        let err = fetch(&plan("other"), &cache, FetchOptions::default()).unwrap_err();
        assert_matches!(err, ArtifactError::ManifestMismatch { .. });
        let frozen = FetchOptions {
            frozen: true,
            ..FetchOptions::default()
        };
        fetch(&plan("fmt"), &cache, frozen).unwrap();
    }

    #[test]
    fn checksum_mismatch_is_reported() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt.tar.gz");
        let _hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let cache = cache_root(dir.path());
        let bogus = format!("sha256:{}", "0".repeat(64));
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&bogus).unwrap(),
                source: local(&dir, &archive),
                upstream: None,
            }],
        };
        let err = fetch(&plan, &cache, FetchOptions::default()).unwrap_err();
        match err {
            ArtifactError::ChecksumMismatch { .. } => {}
            other => panic!("expected ChecksumMismatch, got {other:?}"),
        }
    }

    #[test]
    fn missing_archive_is_reported() {
        let dir = TempDir::new().unwrap();
        let cache = cache_root(dir.path());
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{}", "a".repeat(64)))
                    .unwrap(),
                source: local(&dir, &dir.child("nope.tar.gz")),
                upstream: None,
            }],
        };
        let err = fetch(&plan, &cache, FetchOptions::default()).unwrap_err();
        assert_matches!(err, ArtifactError::MissingArchive { .. });
    }

    /// A hostile local index can name any path in `source.path`; only a
    /// regular file inside the index root, reached without a symlink, is
    /// read.  Every refusal is the same error and names no digest, so the
    /// index learns neither a file's existence nor its sha256 - not even
    /// through a path that passes an outside file and returns to an
    /// archive inside.
    #[test]
    fn archive_outside_the_index_root_is_refused_without_an_oracle() {
        let dir = TempDir::new().unwrap();
        let root = dir.child("registry");
        root.child("probe.zip").write_str("inside").unwrap();
        let secret = dir.child("secret.txt");
        secret.write_str("not for the index").unwrap();
        let secret_hex = hash_file(secret.path()).unwrap();
        let cache = cache_root(dir.path());
        let fetch_path = |path: std::path::PathBuf| {
            let plan = FetchPlan {
                entries: vec![FetchEntry {
                    name: pkg("evil"),
                    version: ver("1.0.0"),
                    checksum: cabin_core::Checksum::parse(&format!("sha256:{}", "a".repeat(64)))
                        .unwrap(),
                    source: FetchSource::LocalArchive {
                        root: root.to_path_buf(),
                        path,
                    },
                    upstream: None,
                }],
            };
            fetch(&plan, &cache, FetchOptions::default()).unwrap_err()
        };
        // The probe itself is read, so the refusals below are not
        // explained by the probe being unreadable.
        assert_matches!(
            fetch_path(root.path().join("probe.zip")),
            ArtifactError::ChecksumMismatch { .. }
        );
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut escapes = vec![
            secret.to_path_buf(),
            root.path().join("packages/../../secret.txt"),
            root.path().join("../missing.txt"),
            root.path().join("../secret.txt/../registry/probe.zip"),
            root.path().join("../registry/probe.zip"),
            root.to_path_buf(),
            root.path().join("probe.zip."),
            root.path().join("probe.zip "),
            root.path().join("NUL.zip"),
        ];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(secret.path(), root.child("link.zip").path()).unwrap();
            std::os::unix::fs::symlink(
                root.child("probe.zip").path(),
                root.child("inner.zip").path(),
            )
            .unwrap();
            escapes.extend([root.path().join("link.zip"), root.path().join("inner.zip")]);
        }
        for path in escapes {
            let err = fetch_path(path.clone());
            assert_matches!(
                err,
                ArtifactError::MissingArchive { .. },
                "{path:?}: {err:?}"
            );
            assert!(!err.to_string().contains(&secret_hex), "{err}");
        }
    }

    /// On Windows a component such as `D:Cargo.toml` is a drive-relative
    /// path of its own; joined onto the root it would name the file in
    /// the current directory of that drive, outside the root.
    #[cfg(windows)]
    #[test]
    fn a_drive_relative_component_does_not_leave_the_index_root() {
        let dir = TempDir::new().unwrap();
        let root = dir.child("registry");
        root.child("pad").create_dir_all().unwrap();
        let cwd = std::env::current_dir().unwrap();
        assert!(cwd.join("Cargo.toml").is_file());
        let drive = match cwd.components().next() {
            Some(Component::Prefix(prefix)) => prefix.as_os_str().to_str().unwrap().to_owned(),
            other => panic!("{other:?}"),
        };
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("evil"),
                version: ver("1.0.0"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{}", "a".repeat(64)))
                    .unwrap(),
                source: FetchSource::LocalArchive {
                    root: root.to_path_buf(),
                    path: PathBuf::from(format!(
                        "{}\\pad\\{drive}Cargo.toml",
                        root.path().display()
                    )),
                },
                upstream: None,
            }],
        };
        let err = fetch(&plan, &cache_root(dir.path()), FetchOptions::default()).unwrap_err();
        assert_matches!(err, ArtifactError::MissingArchive { .. });
    }

    #[test]
    fn archive_inside_the_index_root_may_climb_through_parent_components() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/acme/fmt/fmt.zip");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        dir.child("packages/acme").create_dir_all().unwrap();
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                // The scoped file-registry layout's relative path.
                source: FetchSource::LocalArchive {
                    root: dir.to_path_buf(),
                    path: dir
                        .path()
                        .join("packages/acme/../../archives/acme/fmt/fmt.zip"),
                },
                upstream: None,
            }],
        };
        fetch(&plan, &cache_root(dir.path()), FetchOptions::default()).unwrap();
    }

    #[test]
    fn frozen_uses_existing_cache() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt.tar.gz");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let cache = cache_root(dir.path());
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: local(&dir, &archive),
                upstream: None,
            }],
        };
        fetch(&plan, &cache, FetchOptions::default()).unwrap();
        fetch(
            &plan,
            &cache,
            FetchOptions {
                frozen: true,
                ..FetchOptions::default()
            },
        )
        .unwrap();
    }

    #[test]
    fn frozen_fails_on_cache_miss() {
        let dir = TempDir::new().unwrap();
        let cache = cache_root(dir.path());
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{}", "b".repeat(64)))
                    .unwrap(),
                source: local(&dir, &dir.child("ignored.tar.gz")),
                upstream: None,
            }],
        };
        let err = fetch(
            &plan,
            &cache,
            FetchOptions {
                frozen: true,
                ..FetchOptions::default()
            },
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::FrozenCacheMiss { .. });
    }

    #[test]
    fn re_extracts_when_existing_source_dir_is_incomplete() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt.tar.gz");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let cache = cache_root(dir.path());
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: local(&dir, &archive),
                upstream: None,
            }],
        };
        fetch(&plan, &cache, FetchOptions::default()).unwrap();
        // Corrupt the extracted manifest; next run should re-extract.
        let extracted = cache.source_dir(&hex);
        fs::write(extracted.join("cabin.toml"), "garbage").unwrap();
        fetch(&plan, &cache, FetchOptions::default()).unwrap();
        let body = fs::read_to_string(extracted.join("cabin.toml")).unwrap();
        assert!(body.contains("fmt"));
    }

    #[test]
    fn re_extracts_when_marker_missing_even_if_manifest_present() {
        // A source tree without the completion marker is not a
        // cache hit, even when its `cabin.toml` validates: the next
        // fetch re-extracts it.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt.tar.gz");
        let hex = write_archive(
            &archive,
            &[
                ("cabin.toml", &manifest("fmt", "10.2.1")),
                ("src/main.cc", "int main() { return 0; }\n"),
            ],
        );
        let cache = cache_root(dir.path());
        let extracted = cache.source_dir(&hex);
        let marker = extraction_marker_path(&extracted);
        fs::create_dir_all(&extracted).unwrap();
        fs::write(extracted.join("cabin.toml"), manifest("fmt", "10.2.1")).unwrap();
        assert!(!marker.is_file());
        assert!(!extracted.join("src/main.cc").is_file());
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: local(&dir, &archive),
                upstream: None,
            }],
        };
        fetch(&plan, &cache, FetchOptions::default()).unwrap();
        assert!(marker.is_file());
        assert!(extracted.join("src/main.cc").is_file());
    }

    #[test]
    fn marker_sibling_path_resists_tarball_forgery() {
        // Every archive entry extracts under `source_dir`, so none
        // can land on the sibling marker path.
        let dir = TempDir::new().unwrap();
        let cache = cache_root(dir.path());
        let extracted = cache.source_dir(&"a".repeat(64));
        let marker = extraction_marker_path(&extracted);
        assert!(!marker.starts_with(&extracted));
        assert_eq!(marker.parent(), extracted.parent());
    }

    #[test]
    fn frozen_fails_when_marker_missing_even_if_manifest_present() {
        // The marker-missing setup above, in frozen mode.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt.tar.gz");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let cache = cache_root(dir.path());
        // Also lay down the archive so `ensure_archive` passes
        // and we exercise the source path.
        let dest_archive = cache.archive_path(&hex);
        fs::create_dir_all(dest_archive.parent().unwrap()).unwrap();
        fs::copy(archive.path(), &dest_archive).unwrap();
        let extracted = cache.source_dir(&hex);
        fs::create_dir_all(&extracted).unwrap();
        fs::write(extracted.join("cabin.toml"), manifest("fmt", "10.2.1")).unwrap();
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: local(&dir, &archive),
                upstream: None,
            }],
        };
        let err = fetch(
            &plan,
            &cache,
            FetchOptions {
                frozen: true,
                ..FetchOptions::default()
            },
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::FrozenCacheMiss { .. });
    }

    #[test]
    fn a_rejected_archive_leaves_no_partial_source_tree() {
        // A hostile archive whose first entries extract fine and whose
        // last is refused.  Extraction happens in a scratch sibling
        // directory, so the cache is left exactly as it was: no
        // half-populated source tree, no completion marker, no
        // scratch directory.
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/evil.zip");
        fs::create_dir_all(archive.path().parent().unwrap()).unwrap();
        let f = File::create(archive.path()).unwrap();
        let mut writer = zip::ZipWriter::new(f);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (path, body) in [
            ("cabin.toml", manifest("fmt", "10.2.1")),
            ("src/main.cc", "int main() {}\n".to_owned()),
        ] {
            writer.start_file(path, options).unwrap();
            writer.write_all(body.as_bytes()).unwrap();
        }
        // A symlink entry: rejected by the entry-type gate, after the
        // two regular files above have already been written.
        writer.add_symlink("link", "cabin.toml", options).unwrap();
        writer.finish().unwrap().flush().unwrap();

        let hex = hash_file(archive.path()).unwrap();
        let cache = cache_root(dir.path());
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: local(&dir, &archive),
                upstream: None,
            }],
        };
        let err = fetch(&plan, &cache, FetchOptions::default()).unwrap_err();
        assert_matches!(err, ArtifactError::UnsupportedArchiveEntry(_));
        let source_dir = cache.source_dir(&hex);
        assert!(!source_dir.exists(), "partial source tree left behind");
        assert!(!extraction_marker_path(&source_dir).exists());
        let scratch = fs::read_dir(source_dir.parent().unwrap())
            .unwrap()
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_string_lossy().contains(".partial.")
            })
            .count();
        assert_eq!(scratch, 0, "scratch dir left");
        // The verified archive itself is still cached: only the
        // extraction failed.
        assert!(cache.archive_path(&hex).is_file());
    }

    /// A plan for one `fmt` archive below `dir`, and its digest.
    fn fmt_plan(dir: &TempDir) -> (FetchPlan, String) {
        let archive = dir.child("archives/fmt.zip");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: local(dir, &archive),
                upstream: None,
            }],
        };
        (plan, hex)
    }

    #[test]
    fn a_failed_completion_marker_write_requires_a_fresh_extraction() {
        let dir = TempDir::new().unwrap();
        let (plan, hex) = fmt_plan(&dir);
        let cache = cache_root(dir.path());
        let tree = cache.source_dir(&hex);
        let marker = extraction_marker_path(&tree);
        fs::create_dir_all(&marker).unwrap();
        assert_matches!(
            fetch(&plan, &cache, FetchOptions::default()),
            Err(ArtifactError::Io { path, .. }) if path == marker
        );
        assert!(tree.join("cabin.toml").is_file());

        let stale = tree.join("interrupted");
        fs::write(&stale, "stale").unwrap();
        let frozen = FetchOptions {
            frozen: true,
            ..FetchOptions::default()
        };
        assert_matches!(
            fetch(&plan, &cache, frozen),
            Err(ArtifactError::FrozenCacheMiss { name, version })
                if name == "fmt" && version == "10.2.1"
        );
        assert_eq!(fs::read_to_string(&stale).unwrap(), "stale");
        fs::remove_dir(&marker).unwrap();
        fetch(&plan, &cache, FetchOptions::default()).unwrap();
        assert!(marker.is_file());
        assert!(!stale.try_exists().unwrap());
        assert_eq!(fetch(&plan, &cache, frozen).unwrap().packages.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn no_cache_entry_is_used_through_a_link() {
        for entry in ["archives", "sources/sha256", "marker"] {
            let dir = TempDir::new().unwrap();
            let (plan, hex) = fmt_plan(&dir);
            let elsewhere = dir.child("elsewhere");
            elsewhere.create_dir_all().unwrap();
            let link = match entry {
                "marker" => extraction_marker_path(&cache_root(dir.path()).source_dir(&hex)),
                _ => dir.path().join("cache").join(entry),
            };
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(elsewhere.path(), &link).unwrap();

            let cache = cache_root(dir.path());
            let err = fetch(&plan, &cache, FetchOptions::default()).unwrap_err();
            assert_matches!(err, ArtifactError::LinkInCache { path } if path == link);
            assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        }
    }

    /// A tree another process completes while this one builds it, as
    /// one can without file locks, is taken rather than removed.
    #[test]
    fn a_tree_completed_meanwhile_is_taken() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt.zip");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let entry = FetchEntry {
            name: pkg("fmt"),
            version: ver("10.2.1"),
            checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
            source: local(&dir, &archive),
            upstream: None,
        };
        let source_dir = cache_root(dir.path()).source_dir(&hex);
        ensure_source(&entry, &source_dir, false, |dest| {
            fs::create_dir_all(&source_dir).unwrap();
            extract::extract_zip(archive.path(), &source_dir)?;
            fs::write(source_dir.join("theirs"), "").unwrap();
            File::create(extraction_marker_path(&source_dir)).unwrap();
            extract::extract_zip(archive.path(), dest)
        })
        .unwrap();
        assert!(source_dir.join("theirs").is_file());
    }

    /// Threads that miss one archive at once take turns: one downloads
    /// it and the others take it.
    #[test]
    fn concurrent_downloads_of_one_archive_take_turns() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt.zip");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let (bytes, opened) = (
            fs::read(archive.path()).unwrap(),
            Arc::new(AtomicUsize::new(0)),
        );
        let entry = FetchEntry {
            name: pkg("fmt"),
            version: ver("10.2.1"),
            checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
            source: {
                let opened = Arc::clone(&opened);
                FetchSource::Remote(Arc::new(move || {
                    opened.fetch_add(1, Ordering::Relaxed);
                    // Long enough for the other threads to arrive.
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    Ok(Box::new(std::io::Cursor::new(bytes.clone())))
                }))
            },
            upstream: None,
        };
        let archive_path = cache_root(dir.path()).archive_path(&hex);
        let started = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    started.wait();
                    ensure_archive(&entry, &archive_path, &hex, false)
                        .expect("every thread gets the archive");
                });
            }
        });
        assert_eq!(opened.load(Ordering::Relaxed), 1);
    }

    /// Threads that miss one upstream archive at once, for recipes that
    /// pin it, take turns: one downloads it and the others take it.
    #[test]
    fn concurrent_downloads_of_one_upstream_archive_take_turns() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = TempDir::new().unwrap();
        let scratch = dir.path().join("lib-1.0.tar.gz");
        let pin = crate::recipe::tests::upstream_archive(&scratch, &crate::recipe::tests::UPSTREAM);
        let bytes = fs::read(&scratch).unwrap();
        let upstream = UpstreamProvenance::new(
            "https://example.com/lib-1.0.tar.gz",
            &format!("sha256:{pin}"),
            "tar.gz",
            None,
            Vec::new(),
            Vec::new(),
        )
        .unwrap();
        let downloads = Arc::new(AtomicUsize::new(0));
        let fetch = UpstreamFetch {
            registry: None,
            download: Some({
                let downloads = Arc::clone(&downloads);
                Arc::new(move |_: &UpstreamProvenance, dest: &Path| {
                    downloads.fetch_add(1, Ordering::Relaxed);
                    // Long enough for the other threads to arrive.
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    Ok(fs::write(dest, &bytes)?)
                })
            }),
        };
        let entry = FetchEntry {
            name: pkg("cabin-ports/lib"),
            version: ver("1.0.0"),
            checksum: cabin_core::Checksum::parse(&format!("sha256:{pin}")).unwrap(),
            source: local(&dir, &dir.child("unused.zip")),
            upstream: None,
        };
        let cache = cache_root(dir.path());
        let started = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    started.wait();
                    ensure_upstream(&entry, &fetch, &cache, &upstream, false)
                        .expect("every thread gets the archive");
                });
            }
        });
        assert_eq!(downloads.load(Ordering::Relaxed), 1);
    }

    /// Threads that need one source tree at once take turns: one builds
    /// it and the others take it.
    #[test]
    fn concurrent_builds_of_one_source_tree_take_turns() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt.zip");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let entry = FetchEntry {
            name: pkg("fmt"),
            version: ver("10.2.1"),
            checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
            source: local(&dir, &archive),
            upstream: None,
        };
        let source_dir = cache_root(dir.path()).source_dir(&hex);
        let builds = AtomicUsize::new(0);
        let started = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    started.wait();
                    ensure_source(&entry, &source_dir, false, |dest| {
                        builds.fetch_add(1, Ordering::Relaxed);
                        // Long enough for the other threads to arrive.
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        extract::extract_zip(archive.path(), dest)
                    })
                    .expect("every thread gets the source tree");
                });
            }
        });
        assert_eq!(builds.into_inner(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_an_entry_lock_path_is_not_followed() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt.zip");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest("fmt", "10.2.1"))]);
        let cache = cache_root(dir.path());
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: local(&dir, &archive),
                upstream: None,
            }],
        };
        let mut lock = cache.source_dir(&hex).into_os_string();
        lock.push(".lock");
        let target = dir.path().join("target");
        fs::create_dir_all(cache.source_dir(&hex).parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, lock).unwrap();
        fetch(&plan, &cache, FetchOptions::default()).unwrap_err();
        assert!(!target.exists());
    }

    #[test]
    fn rejects_archive_without_root_cabin_toml() {
        let dir = TempDir::new().unwrap();
        let archive = dir.child("archives/fmt.tar.gz");
        let hex = write_archive(&archive, &[("src/main.cc", "int main() { return 0; }\n")]);
        let cache = cache_root(dir.path());
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("fmt"),
                version: ver("10.2.1"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: local(&dir, &archive),
                upstream: None,
            }],
        };
        let err = fetch(&plan, &cache, FetchOptions::default()).unwrap_err();
        assert_matches!(err, ArtifactError::MissingArchiveManifest { .. });
    }

    /// A recipe archive in `dir` that holds only its manifest, as a
    /// local index names it, with the bytes and the SHA-256 of the
    /// upstream archive the manifest pins.
    fn recipe(dir: &TempDir, upstream: UpstreamFetch) -> (FetchPlan, Vec<u8>, String) {
        use crate::recipe::tests::{UPSTREAM, manifest, upstream_archive};

        let scratch = dir.path().join("lib-1.0.tar.gz");
        let pin = upstream_archive(&scratch, &UPSTREAM);
        let bytes = fs::read(&scratch).unwrap();
        fs::remove_file(&scratch).unwrap();
        let archive = dir.child("archives/lib.zip");
        let hex = write_archive(&archive, &[("cabin.toml", &manifest(&pin, ""))]);
        let plan = FetchPlan {
            entries: vec![FetchEntry {
                name: pkg("cabin-ports/lib"),
                version: ver("1.0.0"),
                checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
                source: local(dir, &archive),
                upstream: Some(upstream),
            }],
        };
        (plan, bytes, pin)
    }

    /// The source tree of a recipe is rebuilt under `recipes/` from the
    /// upstream archive the file registry carries, once: afterwards the
    /// tree, and without it the cached upstream archive, serve a run
    /// that can reach neither the registry's copy nor the network.
    #[test]
    fn a_recipe_is_rebuilt_from_the_upstream_archive_its_registry_carries() {
        let dir = TempDir::new().unwrap();
        let (plan, bytes, pin) = recipe(
            &dir,
            UpstreamFetch {
                registry: Some(dir.path().to_path_buf()),
                download: None,
            },
        );
        let carried = dir.child(format!("upstream/sha256/{pin}.tar.gz"));
        carried.write_binary(&bytes).unwrap();
        let cache = cache_root(dir.path());

        let fetched = fetch(&plan, &cache, FetchOptions::default()).unwrap();
        let tree = &fetched.packages[0].source_dir;
        assert_eq!(*tree, cache.recipe_dir(plan.entries[0].checksum.hex()));
        assert!(tree.join("cabin.toml").is_file());
        assert!(tree.join("src/lib.c").is_file());
        assert!(!tree.join("docs").exists());
        // The tree, its marker and its lock, and no scratch directory.
        assert_eq!(fs::read_dir(tree.parent().unwrap()).unwrap().count(), 3);

        fs::remove_file(carried.path()).unwrap();
        fetch(
            &plan,
            &cache,
            FetchOptions {
                frozen: true,
                ..FetchOptions::default()
            },
        )
        .unwrap();
        fs::remove_dir_all(tree).unwrap();
        let err = fetch(
            &plan,
            &cache,
            FetchOptions {
                frozen: true,
                ..FetchOptions::default()
            },
        )
        .unwrap_err();
        assert_matches!(err, ArtifactError::FrozenCacheMiss { .. }, "{err}");
        fetch(&plan, &cache, FetchOptions::default()).unwrap();
        assert!(tree.join("src/lib.c").is_file());
    }

    /// A caller that copies upstream archives is told where each
    /// recipe's is.  When only the rebuilt tree is still cached the
    /// archive is obtained again, except in a frozen run, which fails.
    #[test]
    fn a_fetch_keeps_and_reports_the_upstream_archive_when_asked() {
        let dir = TempDir::new().unwrap();
        let (plan, bytes, pin) = recipe(
            &dir,
            UpstreamFetch {
                registry: Some(dir.path().to_path_buf()),
                download: None,
            },
        );
        dir.child(format!("upstream/sha256/{pin}.tar.gz"))
            .write_binary(&bytes)
            .unwrap();
        let cache = cache_root(dir.path());
        let relative = Path::new("upstream/sha256").join(format!("{pin}.tar.gz"));
        let cached = dir.path().join("cache").join(&relative);

        let fetched = fetch(&plan, &cache, FetchOptions::default()).unwrap();
        assert!(fetched.packages[0].upstream_archive.is_none());
        fs::remove_file(&cached).unwrap();

        let keep = FetchOptions {
            upstream_archives: true,
            ..FetchOptions::default()
        };
        let frozen = FetchOptions {
            frozen: true,
            ..keep
        };
        let err = fetch(&plan, &cache, frozen).unwrap_err();
        assert_matches!(err, ArtifactError::FrozenCacheMiss { .. }, "{err}");
        for options in [keep, frozen] {
            let fetched = fetch(&plan, &cache, options).unwrap();
            let archive = fetched.packages[0].upstream_archive.as_ref().unwrap();
            assert_eq!(archive.path, cached);
            assert_eq!(archive.relative, relative);
            assert_eq!(archive.hex, pin);
            assert_eq!(fs::read(&cached).unwrap(), bytes);
        }
    }

    /// The checksum a lockfile pins also pins what the archive is,
    /// whatever an index calls it: one whose manifest declares
    /// `upstream` is never a source tree, and one that holds any file a
    /// recipe does not is never rebuilt as a recipe.
    #[test]
    fn an_archive_is_a_recipe_or_a_source_tree_whatever_the_index_calls_it() {
        use crate::recipe::tests::manifest;

        let dir = TempDir::new().unwrap();
        let carried = UpstreamFetch {
            registry: Some(dir.path().to_path_buf()),
            download: None,
        };
        let (mut plan, bytes, pin) = recipe(&dir, carried.clone());
        dir.child(format!("upstream/sha256/{pin}.tar.gz"))
            .write_binary(&bytes)
            .unwrap();
        let cache = cache_root(dir.path());

        // Freshly extracted, and then as a tree an earlier Cabin left
        // in the cache.
        plan.entries[0].upstream = None;
        for _ in 0..2 {
            let err = fetch(&plan, &cache, FetchOptions::default()).unwrap_err();
            assert_matches!(err, ArtifactError::RecipeAsArchive { .. }, "{err}");
            let tree = cache.source_dir(plan.entries[0].checksum.hex());
            fs::create_dir_all(&tree).unwrap();
            fs::write(tree.join("cabin.toml"), manifest(&pin, "")).unwrap();
            File::create(extraction_marker_path(&tree)).unwrap();
        }

        let archive = dir.child("archives/tree.zip");
        let hex = write_archive(
            &archive,
            &[
                ("cabin.toml", &manifest(&pin, "")),
                ("src/lib.c", "int lib(void) { return 99; }\n"),
            ],
        );
        plan.entries[0].checksum = cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap();
        plan.entries[0].source = local(&dir, &archive);
        let err = fetch(&plan, &cache, FetchOptions::default()).unwrap_err();
        assert_matches!(err, ArtifactError::RecipeAsArchive { .. }, "{err}");
        plan.entries[0].upstream = Some(carried);
        let err = fetch(&plan, &cache, FetchOptions::default()).unwrap_err();
        assert_matches!(
            &err,
            ArtifactError::Recipe { source: RecipeError::ForeignFile(file), .. }
                if file == "src/lib.c",
            "{err}"
        );
    }

    /// The upstream archive is downloaded when neither the cache nor
    /// the registry holds it.  Bytes that miss the recipe's pin fail
    /// the fetch and leave nothing in the cache, and a cached archive
    /// that no longer hashes to the pin is downloaded again, never
    /// built from.
    #[test]
    fn a_recipe_downloads_the_upstream_archive_and_holds_it_to_the_pin() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = TempDir::new().unwrap();
        let downloads = Arc::new(AtomicUsize::new(0));
        let served = Arc::new(Mutex::new(b"not the archive".to_vec()));
        let download: Arc<DownloadUpstream> = {
            let (downloads, served) = (Arc::clone(&downloads), Arc::clone(&served));
            Arc::new(move |upstream: &UpstreamProvenance, dest: &Path| {
                assert_eq!(
                    upstream.url().as_str(),
                    "https://example.com/lib-1.0.tar.gz"
                );
                downloads.fetch_add(1, Ordering::Relaxed);
                Ok(fs::write(dest, &*served.lock().unwrap())?)
            })
        };
        let (plan, bytes, _) = recipe(
            &dir,
            UpstreamFetch {
                registry: Some(dir.path().to_path_buf()),
                download: Some(download),
            },
        );
        let cache = cache_root(dir.path());

        let err = fetch(&plan, &cache, FetchOptions::default()).unwrap_err();
        assert_matches!(err, ArtifactError::UpstreamChecksumMismatch { .. }, "{err}");
        let cached = dir.path().join("cache/upstream/sha256");
        // The archives in the cache, their lock files aside.
        let archives = || {
            fs::read_dir(&cached)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_none_or(|extension| extension != "lock"))
                .collect::<Vec<_>>()
        };
        assert_eq!(archives().len(), 0);

        *served.lock().unwrap() = bytes.clone();
        fetch(&plan, &cache, FetchOptions::default()).unwrap();
        fetch(&plan, &cache, FetchOptions::default()).unwrap();
        assert_eq!(downloads.load(Ordering::Relaxed), 2);
        assert_eq!(archives().len(), 1);
        let entry = archives().remove(0);

        fs::write(&entry, b"not the archive").unwrap();
        fs::remove_dir_all(dir.path().join("cache/recipes")).unwrap();
        fetch(&plan, &cache, FetchOptions::default()).unwrap();
        assert_eq!(downloads.load(Ordering::Relaxed), 3);
        assert_eq!(fs::read(&entry).unwrap(), bytes);
        assert_eq!(archives().len(), 1);
    }

    #[test]
    fn a_recipe_fails_when_its_upstream_archive_is_nowhere_and_may_not_be_downloaded() {
        let dir = TempDir::new().unwrap();
        let (plan, ..) = recipe(
            &dir,
            UpstreamFetch {
                registry: Some(dir.path().to_path_buf()),
                download: None,
            },
        );
        let err = fetch(&plan, &cache_root(dir.path()), FetchOptions::default()).unwrap_err();
        assert_matches!(err, ArtifactError::UpstreamUnavailable { .. }, "{err}");
    }

    /// The provenance of an archive that is `bytes`, at `url`.
    fn pinned(url: &str, bytes: &[u8]) -> UpstreamProvenance {
        UpstreamProvenance::new(
            url,
            cabin_core::Checksum::of_bytes(bytes).as_str(),
            "tar.gz",
            None,
            Vec::new(),
            Vec::new(),
        )
        .unwrap()
    }

    type Requests = Arc<Mutex<std::collections::BTreeMap<String, usize>>>;

    /// A download that serves each URL of `served` its bytes and fails
    /// for any other, and how often each URL was asked for.
    fn serving(served: &[(&str, &[u8])]) -> (Arc<DownloadUpstream>, Requests) {
        let served: std::collections::BTreeMap<String, Vec<u8>> = served
            .iter()
            .map(|(url, bytes)| ((*url).to_owned(), bytes.to_vec()))
            .collect();
        let requests = Requests::default();
        let download: Arc<DownloadUpstream> = {
            let requests = Arc::clone(&requests);
            Arc::new(move |upstream: &UpstreamProvenance, dest: &Path| {
                let url = upstream.url().as_str();
                *requests.lock().unwrap().entry(url.to_owned()).or_default() += 1;
                match served.get(url) {
                    Some(bytes) => Ok(fs::write(dest, bytes)?),
                    None => Err(format!("{url} is gone").into()),
                }
            })
        };
        (download, requests)
    }

    /// The archives in the cache of `dir`, their lock files aside.
    fn cached_upstreams(dir: &TempDir) -> usize {
        fs::read_dir(dir.path().join("cache/upstream/sha256"))
            .unwrap()
            .filter(|entry| {
                let path = entry.as_ref().unwrap().path();
                path.extension().is_none_or(|extension| extension != "lock")
            })
            .count()
    }

    /// Each declared URL is asked once, for all the packages that pin
    /// its archive, even when another URL has served the same bytes.
    /// Once the cache holds the archives, neither a second call nor the
    /// build that rebuilds a recipe from one downloads anything.
    #[test]
    fn upstream_archives_are_fetched_once_for_each_url_and_then_reused() {
        let dir = TempDir::new().unwrap();
        let cache = cache_root(dir.path());
        assert!(fetch_upstreams(&[], &cache, None).is_empty());

        let (first, second) = (
            "https://one.example/a.tar.gz",
            "https://two.example/a.tar.gz",
        );
        let other = "https://one.example/b.tar.gz";
        let upstreams = [
            pinned(first, b"a"),
            pinned(other, b"bb"),
            pinned(first, b"a"),
            pinned(second, b"a"),
        ];
        let (name, version) = (pkg("cabin-ports/lib"), ver("1.0.0"));
        let packages: Vec<_> = upstreams
            .iter()
            .map(|upstream| PinnedUpstream {
                name: &name,
                version: &version,
                upstream,
            })
            .collect();
        let (download, requests) = serving(&[(first, b"a"), (other, b"bb"), (second, b"a")]);
        let once: std::collections::BTreeMap<_, _> =
            [first, other, second].map(|url| (url.to_owned(), 1)).into();

        let outcomes = fetch_upstreams(&packages, &cache, Some(&*download));
        let fetched: Vec<_> = outcomes
            .iter()
            .map(|outcome| (outcome.packages.clone(), *outcome.result.as_ref().unwrap()))
            .collect();
        assert_eq!(
            fetched,
            [
                (vec![0, 2], Some(1)),
                (vec![1], Some(2)),
                (vec![3], Some(1))
            ]
        );
        assert_eq!(*requests.lock().unwrap(), once);
        assert_eq!(cached_upstreams(&dir), 2);

        for outcome in fetch_upstreams(&packages, &cache, Some(&*download)) {
            assert_matches!(outcome.result, Ok(None));
        }
        let entry = FetchEntry {
            name: name.clone(),
            version: version.clone(),
            checksum: cabin_core::Checksum::of_bytes(b"unused"),
            source: local(&dir, &dir.child("unused.zip")),
            upstream: None,
        };
        let fetch = UpstreamFetch {
            registry: None,
            download: Some(download),
        };
        for upstream in &upstreams {
            ensure_upstream(&entry, &fetch, &cache, upstream, false).unwrap();
        }
        assert_eq!(*requests.lock().unwrap(), once);
    }

    /// An archive whose download fails, or whose bytes miss the pin, is
    /// asked for once and leaves nothing in the cache, and the others
    /// are fetched all the same, those queued behind it too.  Without a
    /// download, what the cache lacks fails and what it holds does not.
    #[test]
    fn a_failed_upstream_archive_stops_no_other() {
        let dir = TempDir::new().unwrap();
        let cache = cache_root(dir.path());
        // One host's archives: the fifth and sixth queue behind the
        // first and second.
        let urls = ["gone", "wrong", "a", "b", "after-gone", "after-wrong"]
            .map(|archive| format!("https://one.example/{archive}.tar.gz"));
        let upstreams: Vec<_> = urls
            .iter()
            .map(|url| {
                pinned(
                    url,
                    if *url == urls[1] {
                        b"right"
                    } else {
                        url.as_bytes()
                    },
                )
            })
            .collect();
        let (name, version) = (pkg("cabin-ports/lib"), ver("1.0.0"));
        let packages: Vec<_> = upstreams
            .iter()
            .map(|upstream| PinnedUpstream {
                name: &name,
                version: &version,
                upstream,
            })
            .collect();
        let served: Vec<_> = urls[1..]
            .iter()
            .map(|url| (url.as_str(), url.as_bytes()))
            .collect();
        let (download, requests) = serving(&served);

        let outcomes = fetch_upstreams(&packages, &cache, Some(&*download));
        assert_matches!(
            outcomes[0].result,
            Err(ArtifactError::UpstreamDownload { .. })
        );
        assert_matches!(
            outcomes[1].result,
            Err(ArtifactError::UpstreamChecksumMismatch { .. })
        );
        for fetched in &outcomes[2..] {
            assert_matches!(fetched.result, Ok(Some(_)));
        }
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), urls.len());
        assert!(requests.values().all(|asked| *asked == 1));
        assert_eq!(cached_upstreams(&dir), 4);

        let outcomes = fetch_upstreams(&packages, &cache, None);
        for failed in &outcomes[..2] {
            assert_matches!(
                failed.result,
                Err(ArtifactError::UpstreamUnavailable { .. })
            );
        }
        for held in &outcomes[2..] {
            assert_matches!(held.result, Ok(None));
        }
    }

    /// An archive a process sharing the cache puts there while this
    /// call's download of it waits its turn is taken, not downloaded.
    #[test]
    fn an_upstream_archive_cached_meanwhile_is_not_downloaded() {
        let dir = TempDir::new().unwrap();
        let cache = cache_root(dir.path());
        // One host's archives: the fifth queues behind the first, whose
        // download leaves the fifth in the cache as another process would.
        let urls: Vec<_> = (0..5)
            .map(|archive| format!("https://one.example/{archive}.tar.gz"))
            .collect();
        let upstreams: Vec<_> = urls.iter().map(|url| pinned(url, url.as_bytes())).collect();
        let (name, version) = (pkg("cabin-ports/lib"), ver("1.0.0"));
        let packages: Vec<_> = upstreams
            .iter()
            .map(|upstream| PinnedUpstream {
                name: &name,
                version: &version,
                upstream,
            })
            .collect();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let download: Arc<DownloadUpstream> = {
            let asked = Arc::clone(&asked);
            let (first, fifth) = (urls[0].clone(), urls[4].clone());
            let entry = cache.upstream_path(&upstreams[4]);
            Arc::new(move |upstream: &UpstreamProvenance, dest: &Path| {
                let url = upstream.url().as_str();
                asked.lock().unwrap().push(url.to_owned());
                if url == first {
                    fs::write(&entry, &fifth)?;
                }
                Ok(fs::write(dest, url)?)
            })
        };

        let outcomes = fetch_upstreams(&packages, &cache, Some(&*download));
        for fetched in &outcomes[..4] {
            assert_matches!(fetched.result, Ok(Some(_)));
        }
        assert_matches!(outcomes[4].result, Ok(None));
        assert_eq!(asked.lock().unwrap().len(), 4);
    }

    /// As many archives download at once as the limits allow, in all
    /// and from one host, and no more.
    #[test]
    fn upstream_downloads_are_bounded_in_all_and_for_each_host() {
        use std::collections::BTreeMap;
        use std::sync::Condvar;

        #[derive(Default)]
        struct Flight {
            hosts: BTreeMap<String, usize>,
            most: usize,
            most_of_a_host: usize,
        }

        let dir = TempDir::new().unwrap();
        let upstreams: Vec<_> = ["a", "b", "c"]
            .iter()
            .flat_map(|host| {
                (0..2 * UPSTREAM_DOWNLOADS_PER_HOST).map(move |archive| {
                    let url = format!("https://{host}.example/{archive}.tar.gz");
                    pinned(&url, url.as_bytes())
                })
            })
            .collect();
        let (name, version) = (pkg("cabin-ports/lib"), ver("1.0.0"));
        let packages: Vec<_> = upstreams
            .iter()
            .map(|upstream| PinnedUpstream {
                name: &name,
                version: &version,
                upstream,
            })
            .collect();
        let flight = Arc::new((Mutex::new(Flight::default()), Condvar::new()));
        let landed = Arc::clone(&flight);
        let download = move |upstream: &UpstreamProvenance,
                             dest: &Path|
              -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let host = upstream.url().host_str().unwrap().to_owned();
            let mut now = flight.0.lock().unwrap();
            *now.hosts.entry(host.clone()).or_default() += 1;
            now.most = now.most.max(now.hosts.values().sum());
            now.most_of_a_host = now.most_of_a_host.max(now.hosts[&host]);
            flight.1.notify_all();
            // Each waits for as many as may download at once, so the
            // limit is seen reached, and then for any more to arrive; a
            // fetch that never reaches it fails the assertion below
            // after the wait.
            let (now, _) = flight
                .1
                .wait_timeout_while(now, std::time::Duration::from_secs(10), |now| {
                    now.most < UPSTREAM_DOWNLOADS
                })
                .unwrap();
            drop(now);
            std::thread::sleep(std::time::Duration::from_millis(50));
            *flight.0.lock().unwrap().hosts.get_mut(&host).unwrap() -= 1;
            Ok(fs::write(dest, upstream.url().as_str())?)
        };

        for outcome in fetch_upstreams(&packages, &cache_root(dir.path()), Some(&download)) {
            outcome.result.unwrap();
        }
        let flight = landed.0.lock().unwrap();
        assert_eq!(flight.most, UPSTREAM_DOWNLOADS);
        assert_eq!(flight.most_of_a_host, UPSTREAM_DOWNLOADS_PER_HOST);
    }
}
