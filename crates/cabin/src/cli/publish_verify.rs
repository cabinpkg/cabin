//! Publish verification: before `cabin publish` writes or uploads
//! anything, each package of the batch is built from the archive that
//! would be published, and each port, or with `--consumer-tests` each
//! package, is tested through its consumers.
//!
//! The archive is extracted into a temporary directory and built there
//! as `cabin build` builds a package, so a file the archive lacks
//! fails the build however complete the checkout is.  A port's archive
//! is a recipe, not a source tree: its consumer tests, in the port's
//! `tests/` directory, are built against it and run instead.  Registry
//! dependencies resolve through the usual pipeline against the
//! registry the publish targets, with one substitution
//! ([`Candidates`]): the names of the batch's own packages are read
//! from a scratch file registry that holds exactly the staged
//! candidates.  No `[patch]` or `[source-replacement]` applies, so
//! nothing local stands in for what the registry serves.  Apart from
//! consumer tests, no test target is built or run.
//!
//! The packages verify side by side, as many at once as the user's
//! configuration sets build jobs, each in build directories of its own
//! and with Ninja holding back jobs while the load is over the CPU
//! count.  What a verification writes is held until it is done and then
//! written in one piece.
//!
//! A port's upstream archive is downloaded when its recipe is first
//! rebuilt, unless `--fetch-first` had every port's put in the cache
//! before the first verification ([`fetch_upstreams`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use cabin_build::ManifestTargetSelector;
use cabin_core::{DependencyKind, TargetKind};
use cabin_package::StagedPackage;
use cabin_publish::{Built, GENERATED_CONSUMER};
use camino::Utf8Path;

use super::build_prep::{
    DevActivation, PreparedWorkspace, WorkspacePipelineArgs, build_prepared, prepare_workspace_with,
};
use super::config::{IndexSourceKind, ResolvedIndexSource};
use super::resolve::Candidates;
use super::{Reporter, ToolchainSelectionArgs, WorkspaceSelectionArgs};

/// The file registry at `dir` as the source of a build's registry
/// dependencies.
pub(super) fn file_registry(dir: &Path) -> Result<ResolvedIndexSource> {
    let dir = Utf8Path::from_path(dir)
        .with_context(|| format!("registry path {} is not valid UTF-8", dir.display()))?;
    Ok(ResolvedIndexSource {
        kind: IndexSourceKind::Path(dir.to_path_buf()),
        user_chosen: true,
        from_project: false,
    })
}

/// Add `prepared`, a build of `package`, to `built`.  The source tree
/// of a `port` is digested before anything is built in it.
fn note(built: &mut Built, prepared: &PreparedWorkspace, package: &str, port: bool) -> Result<()> {
    let mut toolchain = prepared.detection_report.build_identity();
    for tool in ["cc", "cxx", "ar"] {
        // A banner can name where its tool is installed.
        if let Some(tool) = toolchain[tool].as_object_mut() {
            tool.remove("raw_version_line");
        }
    }
    if !built.toolchains.contains(&toolchain) {
        built.toolchains.push(toolchain);
    }
    if let Some(index) = prepared.graph.index_of(package) {
        // A build dependency is built for the build machine, with
        // features resolved apart.
        let contexts = [
            Some(&prepared.enabled_features),
            prepared
                .build_context
                .as_ref()
                .map(|context| &context.enabled_features),
        ];
        for features in contexts.into_iter().flatten() {
            built
                .features
                .extend(features.get(&index).into_iter().flatten().cloned());
        }
        if port && built.tree.is_none() {
            let tree = &prepared.graph.packages[index].manifest_dir;
            built.tree = Some(
                cabin_publish::tree_digest(tree)
                    .with_context(|| format!("failed to read {}", tree.display()))?,
            );
        }
    }
    built.dependencies.extend(
        prepared
            .checksums
            .iter()
            .filter(|((name, _), _)| name != package)
            .map(|((name, version), checksum)| (format!("{name} {version}"), checksum.clone())),
    );
    Ok(())
}

/// Verify every package of `batch`, started in its order, starting none
/// after the first that fails and failing with the first in that order.
/// Each comes with the manifest it was staged from and the registry its
/// dependencies are read from, `None` when there is none to read and
/// the batch is its own only source.  `token` is the credential for
/// those registries when it is not a stored one; `tests` is what
/// [`consumer_tests`] takes, and `test_timeout` limits each of them.
///
/// With `keep_going`, a package that fails is reported and the others
/// go on in [`dependency_order`], each waiting for the packages before
/// it whose names it needs, and the first that waits for none still
/// under way starting next; a package that depends on a name the batch
/// failed to verify, any version of it, is skipped.
/// Any failure or skip fails the whole call, after a list of them all,
/// so what the caller writes still needs every package verified.
pub(super) fn verify(
    batch: &[(&StagedPackage, &Path, Option<ResolvedIndexSource>)],
    token: Option<&cabin_credentials::Token>,
    tests: Option<&Path>,
    test_timeout: Option<Duration>,
    keep_going: bool,
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<Vec<Built>> {
    // Dropped, and so deleted, after everything that holds a file in it.
    let scratch = tempfile::Builder::new()
        .prefix("cabin-publish-")
        .tempdir()
        .context("failed to create a temporary build directory")?;
    let registry = scratch.path().join("registry");
    let mut names = BTreeSet::new();
    for (staged, _, _) in batch {
        cabin_publish::write_candidate(staged, &registry)?;
        names.insert(staged.name.clone());
    }
    let candidates_alone = file_registry(&registry)?;
    let verify_one = |number: usize| -> Result<Built> {
        let (staged, manifest_path, target) = &batch[number];
        let target = target.as_ref().unwrap_or(&candidates_alone);
        reporter.status(
            "Verifying",
            format_args!("{} {}", staged.name.as_str(), staged.version),
        );
        let candidates = Candidates {
            registry: &registry,
            names: &names,
            target,
            token,
        };
        let work = scratch.path().join(number.to_string());
        let (verified, how) = if let Some(tests) = consumer_tests(staged, manifest_path, tests)? {
            (
                run_consumer_tests(
                    staged,
                    &tests,
                    &work,
                    &candidates,
                    test_timeout,
                    reporter,
                    color,
                ),
                "running its consumer tests",
            )
        } else {
            (
                build(staged, &work, &candidates, reporter, color),
                "building its packaged archive",
            )
        };
        verified.with_context(|| {
            format!(
                "failed to verify `{} {}` by {how}",
                staged.name.as_str(),
                staged.version
            )
        })
    };
    let workers = workers(batch.len())?;
    let order = if keep_going {
        dependency_order(batch)
    } else {
        (0..batch.len()).collect()
    };
    // The earlier positions of `order` each one waits for.
    let waits: Vec<Vec<usize>> = order
        .iter()
        .enumerate()
        .map(|(position, &number)| {
            let needed: BTreeSet<&str> = needs(batch[number].0).collect();
            (0..position)
                .filter(|&earlier| {
                    keep_going && needed.contains(batch[order[earlier]].0.name.as_str())
                })
                .collect()
        })
        .collect();
    let queue = Mutex::new(Queue {
        left: (0..order.len()).collect(),
        outcomes: order.iter().map(|_| None).collect(),
        stop: false,
    });
    let changed = Condvar::new();
    let printing = Mutex::new(());
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    std::thread::scope(|scope| {
        // No worker takes a package before all have started.
        let mut starting = lock(&queue);
        for _ in 0..workers {
            let (verify_one, order, waits) = (&verify_one, &order, &waits);
            let (queue, changed, printing, dispatch) = (&queue, &changed, &printing, &dispatch);
            let spawned = std::thread::Builder::new().spawn_scoped(scope, move || {
                tracing::dispatcher::with_default(dispatch, || {
                    // A panic stops the others rather than leave them
                    // waiting for what it was verifying.
                    let _wake = Wake(queue, changed);
                    loop {
                        let (position, skipped) =
                            take(queue, changed, waits, |position, outcomes| {
                                let unverified: BTreeSet<&str> = waits[position]
                                    .iter()
                                    .filter(|&&earlier| {
                                        !matches!(outcomes[earlier], Some(Outcome::Verified(_)))
                                    })
                                    .map(|&earlier| batch[order[earlier]].0.name.as_str())
                                    .collect();
                                needs(batch[order[position]].0)
                                    .find(|name| unverified.contains(name))
                                    .map(|dependency| {
                                        format!(
                                            "it depends on `{dependency}`, which was not verified"
                                        )
                                    })
                            });
                        for (position, why) in skipped {
                            let staged = batch[order[position]].0;
                            let _printing = lock(printing);
                            reporter.status(
                                "Skipping",
                                format_args!(
                                    "`{} {}`: {why}",
                                    staged.name.as_str(),
                                    staged.version
                                ),
                            );
                        }
                        let Some(position) = position else { break };
                        let (verified, captured) = if workers == 1 {
                            (verify_one(order[position]), None)
                        } else {
                            let (verified, captured) = super::term_verbosity::capture(|| {
                                super::ninja::sharing_the_cpus(|| verify_one(order[position]))
                            });
                            (verified, Some(captured))
                        };
                        // Before anything is written, so no worker starts
                        // another package meanwhile.
                        if !keep_going && verified.is_err() {
                            lock(queue).stop = true;
                        }
                        let verified = {
                            let side_by_side = captured.is_some();
                            let _printing = lock(printing);
                            let written = captured.map_or(Ok(()), |captured| captured.replay());
                            let verified = replayed(verified, written, || {
                                let staged = batch[order[position]].0;
                                format!(
                                    "failed to write the output of verifying `{} {}`",
                                    staged.name.as_str(),
                                    staged.version
                                )
                            });
                            if !keep_going && verified.is_err() {
                                lock(queue).stop = true;
                            }
                            match (&verified, keep_going) {
                                (Err(error), true) => {
                                    render_failure(batch[order[position]].0, error, color);
                                }
                                // Its error comes once every worker is done,
                                // after what the others wrote meanwhile.
                                (Err(_), false) if side_by_side => {
                                    name(batch[order[position]].0, color);
                                }
                                _ => {}
                            }
                            verified
                        };
                        let mut queue = lock(queue);
                        queue.outcomes[position] = Some(match verified {
                            Ok(built) => Outcome::Verified(built),
                            Err(error) => Outcome::Failed(error),
                        });
                        changed.notify_all();
                    }
                });
            });
            if let Err(error) = spawned {
                starting.stop = true;
                return Err(error);
            }
        }
        Ok(())
    })
    .context("failed to start a thread to verify packages on")?;

    let outcomes = queue
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
        .outcomes;
    let mut all: Vec<Option<Built>> = batch.iter().map(|_| None).collect();
    let mut failures = Vec::new();
    let mut problems = Vec::new();
    for (&number, outcome) in order.iter().zip(outcomes) {
        let staged = batch[number].0;
        let package = format!("`{} {}`", staged.name.as_str(), staged.version);
        match outcome {
            Some(Outcome::Verified(built)) => all[number] = Some(built),
            Some(Outcome::Failed(error)) => {
                let code = crate::error_rendering::error_code(&error);
                problems.push(format!(
                    "{package} failed: {}",
                    code.as_deref().unwrap_or("no code")
                ));
                failures.push((staged, error));
            }
            Some(Outcome::Skipped(why)) => problems.push(format!("{package} skipped: {why}")),
            None => {}
        }
    }
    if !keep_going {
        let mut failures = failures.into_iter();
        let Some((staged, first)) = failures.next() else {
            return Ok(all.into_iter().flatten().collect());
        };
        // Those that were under way when the first failed.
        for (staged, later) in failures {
            render_failure(staged, &later, color);
        }
        name_failure(staged, &first, color);
        return Err(first);
    }
    if problems.is_empty() {
        return Ok(all.into_iter().flatten().collect());
    }
    bail!(
        "{} of the {} packages were not verified:\n  {}",
        problems.len(),
        batch.len(),
        problems.join("\n  ")
    )
}

/// Put the upstream archive of every port of `batch` in the cache its
/// verification reads, before any package is verified:
/// [`cabin_artifact::fetch_upstreams`], with the download a verifying
/// build makes under the user's configuration, the only one such a
/// build has.  Every archive that fails is reported, and the call then
/// fails with a list of the ports that pin one, in the batch's order,
/// each with the code of its error, in the form of [`verify`]'s
/// closing list.
pub(super) fn fetch_upstreams(
    batch: &[&StagedPackage],
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<()> {
    let ports: Vec<_> = batch
        .iter()
        .filter_map(|staged| {
            Some(cabin_artifact::PinnedUpstream {
                name: &staged.name,
                version: &staged.version,
                upstream: staged.metadata.upstream.as_ref()?,
            })
        })
        .collect();
    if ports.is_empty() {
        return Ok(());
    }
    let config = super::config::load_user_config()?;
    let cache_dir = match super::config::resolve_cache_dir(None, &config) {
        Some((path, _)) => path,
        None => super::user_cache_dir()?,
    };
    let download = (!super::config::effective_offline(false)?).then(|| {
        super::resolve::upstream_download(
            config
                .upstream_mirrors
                .as_ref()
                .map_or(&[], |mirrors| mirrors.value.as_slice()),
            reporter,
        )
    });
    reporter.status("Fetching", format_args!("the ports' upstream archives"));
    let outcomes = cabin_artifact::fetch_upstreams(
        &ports,
        &cabin_artifact::ArtifactCache::new(cache_dir),
        download.as_deref(),
    );
    let (mut downloaded, mut cached, mut bytes) = (0_usize, 0_usize, 0_u64);
    let mut problems = BTreeMap::new();
    for outcome in outcomes {
        match outcome.result {
            Ok(None) => cached += 1,
            Ok(Some(size)) => {
                downloaded += 1;
                bytes += size;
            }
            Err(error) => {
                let error = anyhow::Error::new(error);
                crate::error_rendering::render_error(&error, color);
                let code = crate::error_rendering::error_code(&error);
                for port in outcome.packages {
                    problems.insert(
                        port,
                        format!(
                            "`{} {}` failed: {}",
                            ports[port].name.as_str(),
                            ports[port].version,
                            code.as_deref().unwrap_or("no code")
                        ),
                    );
                }
            }
        }
    }
    if problems.is_empty() {
        reporter.status(
            "Fetched",
            format_args!(
                "upstream archives: {downloaded} downloaded ({}), {cached} already cached",
                super::gc::human_bytes(bytes)
            ),
        );
        return Ok(());
    }
    bail!(
        "the upstream archives of {} of the {} packages were not fetched, so the packages were not verified:\n  {}",
        problems.len(),
        batch.len(),
        problems.into_values().collect::<Vec<_>>().join("\n  ")
    )
}

/// Render `error`, which verifying `staged` failed with.
fn render_failure(staged: &StagedPackage, error: &anyhow::Error, color: cabin_core::ColorChoice) {
    name_failure(staged, error, color);
    crate::error_rendering::render_error(error, color);
}

/// What `verified` comes to once its held output is `written`: a
/// checked write that was lost fails it first, as it would have stopped
/// the verification when written as it was made, with `what` as its
/// context.  A consumer test's write, from the only checked reporter,
/// fails as their runner's does when it loses one; a diagnostic's as
/// itself.
fn replayed<T>(
    verified: Result<T>,
    written: Result<(), (super::term_verbosity::Checked, std::io::Error)>,
    what: impl FnOnce() -> String,
) -> Result<T> {
    written
        .map_err(|(by, error)| match by {
            super::term_verbosity::Checked::Reporter => {
                anyhow::Error::new(cabin_test::TestRunError::SinkIo(error))
            }
            _ => anyhow::Error::new(error),
        })
        .with_context(what)
        .and(verified)
}

/// Name `staged` when the diagnostic `error` renders as would not:
/// packages verify side by side, so the order of their failures does
/// not tell.
fn name_failure(staged: &StagedPackage, error: &anyhow::Error, color: cabin_core::ColorChoice) {
    if crate::error_rendering::shows_only_a_diagnostic(error) {
        name(staged, color);
    }
}

/// Write on stderr that verifying `staged` failed.
fn name(staged: &StagedPackage, color: cabin_core::ColorChoice) {
    let _ = crate::error_rendering::write_plain_error(
        &mut crate::term_setup::stderr_stream(color),
        &format!(
            "failed to verify `{} {}`",
            staged.name.as_str(),
            staged.version
        ),
    );
}

/// What became of a package of the batch.
enum Outcome {
    Verified(Built),
    Failed(anyhow::Error),
    Skipped(String),
}

/// The packages left to verify and what became of the others, by their
/// positions in `order`: the batch's own, or with `keep_going` its
/// [`dependency_order`].
struct Queue {
    left: Vec<usize>,
    outcomes: Vec<Option<Outcome>>,
    /// Start nothing more: a package failed without `keep_going`, or a
    /// worker panicked.
    stop: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Stops the workers when the one holding it panics.
struct Wake<'a>(&'a Mutex<Queue>, &'a Condvar);

impl Drop for Wake<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            lock(self.0).stop = true;
            self.1.notify_all();
        }
    }
}

/// Take the first position left whose `waits` are all done, waiting
/// while none is, or `None` when nothing more is to start.  On the way,
/// each position `skip` gives a reason for, from the outcomes so far, is
/// done as skipped, and returned with it.
fn take(
    queue: &Mutex<Queue>,
    changed: &Condvar,
    waits: &[Vec<usize>],
    skip: impl Fn(usize, &[Option<Outcome>]) -> Option<String>,
) -> (Option<usize>, Vec<(usize, String)>) {
    let mut skipped = Vec::new();
    let mut queue = lock(queue);
    loop {
        if queue.stop || queue.left.is_empty() {
            return (None, skipped);
        }
        let ready = queue.left.iter().position(|&position| {
            waits[position]
                .iter()
                .all(|&earlier| queue.outcomes[earlier].is_some())
        });
        let Some(index) = ready else {
            queue = changed.wait(queue).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        let position = queue.left.remove(index);
        let Some(why) = skip(position, &queue.outcomes) else {
            return (Some(position), skipped);
        };
        queue.outcomes[position] = Some(Outcome::Skipped(why.clone()));
        skipped.push((position, why));
        changed.notify_all();
    }
}

/// How many packages verify at once: as many as the user's
/// configuration sets build jobs (`CABIN_BUILD_JOBS`, `[build] jobs`,
/// else one per CPU), and no more than there are.
fn workers(packages: usize) -> Result<usize> {
    let jobs = match super::config::resolve_build_jobs(None, &super::config::load_user_config()?)? {
        Some(jobs) => usize::try_from(jobs.get()).unwrap_or(usize::MAX),
        None => std::thread::available_parallelism().map_or(1, NonZeroUsize::get),
    };
    Ok(jobs.min(packages).max(1))
}

/// The names `staged` depends on outside its tests, optional and
/// platform-specific dependencies included.
fn needs(staged: &StagedPackage) -> impl Iterator<Item = &str> {
    staged
        .package
        .dependencies
        .iter()
        .filter(|dependency| dependency.kind != DependencyKind::Dev)
        .map(|dependency| dependency.name.as_str())
}

/// The positions of `batch`, each package after every package of the
/// batch whose name it [`needs`], so a skip is known before its build;
/// otherwise, and where a cycle leaves no such order, the batch's own.
fn dependency_order(batch: &[(&StagedPackage, &Path, Option<ResolvedIndexSource>)]) -> Vec<usize> {
    let mut waiting = BTreeMap::<&str, usize>::new();
    for (staged, _, _) in batch {
        *waiting.entry(staged.name.as_str()).or_default() += 1;
    }
    let mut left: Vec<usize> = (0..batch.len()).collect();
    let mut order = Vec::with_capacity(batch.len());
    while !left.is_empty() {
        let ready = left.iter().position(|&number| {
            let own = batch[number].0.name.as_str();
            needs(batch[number].0)
                .all(|name| name == own || waiting.get(name).is_none_or(|count| *count == 0))
        });
        let number = left.remove(ready.unwrap_or(0));
        if let Some(count) = waiting.get_mut(batch[number].0.name.as_str()) {
            *count -= 1;
        }
        order.push(number);
    }
    order
}

fn build(
    staged: &StagedPackage,
    work: &Path,
    candidates: &Candidates<'_>,
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<Built> {
    let archive = work.join("archive.zip");
    let package = work.join("package");
    fs::create_dir_all(work).with_context(|| format!("failed to create {}", work.display()))?;
    fs::write(&archive, &staged.archive_bytes)
        .with_context(|| format!("failed to write {}", archive.display()))?;
    cabin_artifact::safe_extract_zip(
        &archive,
        &package,
        cabin_artifact::SafeExtractOptions::default(),
    )?;
    // The archive of a workspace's root package is a workspace with a
    // default selection of its own.
    let prepared = prepare(
        &package.join("cabin.toml"),
        &work.join("build"),
        Some(staged.name.as_str()),
        DevActivation::Disabled,
        candidates,
        reporter,
    )?;
    let mut built = Built::default();
    note(&mut built, &prepared, staged.name.as_str(), false)?;
    let jobs = super::config::resolve_build_jobs(None, &prepared.effective_config)?;
    build_prepared(&prepared, None, false, color, jobs, reporter)?;
    Ok(built)
}

/// Test the package `staged` through its consumers in `tests`: the
/// generated one, which builds every target the package builds by default
/// and links its libraries from `tests/main.cc` and `tests/main.c`, and
/// each consumer package, a directory of `tests` that holds a
/// `cabin.toml`.  At least one consumer test must run on this platform.
fn run_consumer_tests(
    staged: &StagedPackage,
    tests: &Path,
    work: &Path,
    candidates: &Candidates<'_>,
    timeout: Option<Duration>,
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<Built> {
    let port = staged.name.as_str();
    let mut built = Built::default();
    let has_test = |file: &str| tests.join(file).is_file();
    let plan = |msvc| {
        cabin_publish::generated_consumer(&staged.package, has_test, msvc)
            .with_context(|| format!("cannot test `{port}` with {}", tests.display()))
    };
    let mut generated = plan(false)?;
    let consumer = work.join("consumer");
    fs::create_dir_all(&consumer)
        .with_context(|| format!("failed to create {}", consumer.display()))?;
    for (_, source) in &generated.tests {
        fs::copy(tests.join(source), consumer.join(source))
            .with_context(|| format!("failed to copy {}", tests.join(source).display()))?;
    }
    let mut ran = 0;
    if !generated.port_targets.is_empty() || !generated.tests.is_empty() {
        let manifest = consumer.join("cabin.toml");
        let prepare_consumer =
            |generated: &cabin_publish::GeneratedConsumer| -> Result<PreparedWorkspace> {
                fs::write(&manifest, &generated.manifest)
                    .with_context(|| format!("failed to write {}", manifest.display()))?;
                prepare(
                    &manifest,
                    &work.join("build"),
                    Some(GENERATED_CONSUMER),
                    // Its tests then count toward the standards resolution prefers.
                    DevActivation::SelectedPrimaries,
                    candidates,
                    reporter,
                )
            };
        let mut prepared = prepare_consumer(&generated)?;
        // The dialect is known once the compiler is detected.
        if cabin_build::Dialect::from_compiler_kind(prepared.detection_report.lead().identity.kind)
            == cabin_build::Dialect::Msvc
        {
            let floored = plan(true)?;
            if floored != generated {
                // Resolved afresh: the first resolution preferred for the
                // levels this plan no longer compiles at.
                fs::remove_file(consumer.join("cabin.lock"))
                    .with_context(|| format!("failed to remove {}", consumer.display()))?;
                prepared = prepare_consumer(&floored)?;
                generated = floored;
            }
        }
        note(&mut built, &prepared, port, true)?;
        let selectors = generated
            .port_targets
            .iter()
            .map(|name| (port, name.as_str()))
            .chain(
                generated
                    .tests
                    .iter()
                    .map(|(target, _)| (GENERATED_CONSUMER, *target)),
            )
            .map(|(package, name)| ManifestTargetSelector {
                package: Some(package.to_owned()),
                name: name.to_owned(),
            })
            .collect();
        ran += build_and_run(&prepared, selectors, timeout, reporter, color)?;
    }

    let mut packages = Vec::new();
    match fs::read_dir(tests) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        entries => {
            for entry in entries.with_context(|| format!("failed to read {}", tests.display()))? {
                let path = entry
                    .with_context(|| format!("failed to read {}", tests.display()))?
                    .path();
                let hidden = path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with('.'));
                if !hidden && path.join("cabin.toml").is_file() {
                    packages.push(path);
                }
            }
        }
    }
    packages.sort();
    let platform = cabin_core::TargetPlatform::current();
    let here = cabin_core::ConditionContext::platform_only(&platform);
    for (number, path) in packages.iter().enumerate() {
        let declared = cabin_manifest::load_manifest(path.join("cabin.toml"))?.package;
        let uses: Vec<&cabin_core::Dependency> = declared
            .iter()
            .flat_map(|declared| &declared.dependencies)
            .filter(|dependency| dependency.name == staged.name)
            .collect();
        let (Some(declared), false) = (&declared, uses.is_empty()) else {
            bail!(
                "{} is no consumer package of `{port}`: it does not depend on it",
                path.display()
            );
        };
        let applies: Vec<_> = uses
            .into_iter()
            .filter(|dependency| {
                dependency
                    .condition
                    .as_ref()
                    .is_none_or(|condition| condition.evaluate(&here))
            })
            .collect();
        // Before its build is prepared, which another platform's
        // consumer may not survive here.
        if applies.is_empty() {
            reporter.status(
                "Skipping",
                format_args!(
                    "{}: its dependency on `{port}` does not apply on this platform",
                    path.display()
                ),
            );
            continue;
        }
        // Built from a copy, as a build writes a lockfile beside the
        // manifest, and resolved afresh, as one there pins what the
        // registry served before.
        let copy = work.join("packages").join(number.to_string());
        copy_dir(path, &copy)
            .with_context(|| format!("failed to copy {} to {}", path.display(), copy.display()))?;
        match fs::remove_file(copy.join("cabin.lock")) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                return Err(err).context(format!("failed to remove {}", copy.display()));
            }
            _ => {}
        }
        let prepared = prepare(
            &copy.join("cabin.toml"),
            &work.join(format!("build-{number}")),
            // Its workspace members, whose declarations are not read here,
            // are not built.
            Some(declared.name.as_str()),
            DevActivation::SelectedPrimaries,
            candidates,
            reporter,
        )?;
        let graph = &prepared.graph;
        // The graph holds the port whenever any platform's dependency
        // on it is active, so its presence does not say this build uses it.
        let builds = graph.root_package.is_some_and(|consumer| {
            applies.iter().any(|dependency| {
                !dependency.optional
                    || prepared
                        .feature_resolution
                        .is_optional_dep_enabled(consumer, port)
            })
        });
        let Some(index) = graph.index_of(port).filter(|_| builds) else {
            bail!(
                "consumer package {} does not build `{port}`: its dependency on it is optional \
                 and left off",
                path.display()
            );
        };
        let version = &graph.packages[index].package.version;
        if *version != staged.version {
            bail!(
                "consumer package {} builds `{port} {version}`, not the {} it tests",
                path.display(),
                staged.version
            );
        }
        // A path dependency wins over the candidates.  The graph also
        // holds one an optional dependency left off declares.
        if let Some(copied) = candidates.names.iter().find(|name| {
            graph.index_of(name.as_str()).is_some_and(|package| {
                graph.packages[package].kind != cabin_workspace::PackageKind::Registry
                    && prepared.feature_resolution.included.contains(&package)
            })
        }) {
            bail!(
                "consumer package {} builds a local copy of `{}`, not the one this publish stages",
                path.display(),
                copied.as_str()
            );
        }
        let selectors: Vec<ManifestTargetSelector> = cabin_build::select_targets_of_kind(
            &prepared.graph,
            Some(&prepared.resolved_selection.packages),
            TargetKind::Test,
        )
        .into_iter()
        .filter(|selector| {
            cabin_build::selector_required_features_met(
                selector,
                &prepared.graph,
                &prepared.enabled_features,
            )
        })
        .collect();
        if selectors.is_empty() {
            bail!(
                "consumer package {} has no `test` target to run",
                path.display()
            );
        }
        note(&mut built, &prepared, port, true)?;
        ran += build_and_run(&prepared, selectors, timeout, reporter, color)?;
    }
    if ran == 0 {
        bail!(
            "no consumer test of `{port}` runs on this platform: a package with a library tests it \
             from {}, and one without tests its programs from a consumer package there",
            tests.display()
        );
    }
    Ok(built)
}

/// Prepare the workspace of `manifest` for a verifying build in
/// `build_dir`, selecting `package` (else the default selection).
fn prepare(
    manifest: &Path,
    build_dir: &Path,
    package: Option<&str>,
    dev: DevActivation,
    candidates: &Candidates<'_>,
    reporter: Reporter,
) -> Result<PreparedWorkspace> {
    // `no_patches`: the registry is read as it is.
    prepare_workspace_with(
        &WorkspacePipelineArgs {
            manifest_path: Some(manifest),
            offline: false,
            cache_dir: None,
            build_dir: Some(build_dir),
            locked: false,
            frozen: false,
            no_patches: true,
            features: &[],
            all_features: false,
            no_default_features: false,
            index_path: None,
            index_url: None,
            profile: None,
            release: false,
            workspace_selection: &WorkspaceSelectionArgs {
                package: package.into_iter().map(str::to_owned).collect(),
                ..WorkspaceSelectionArgs::default()
            },
            toolchain: &ToolchainSelectionArgs::default(),
            dev,
            build_context: true,
            install: false,
        },
        Some(candidates),
        reporter,
    )
}

/// Build `selectors` of `prepared` and run the `test` targets of its
/// selected packages among them, one at a time.  Returns how many ran;
/// any that failed, timed out or did not start refuses the publish.
fn build_and_run(
    prepared: &PreparedWorkspace,
    selectors: Vec<ManifestTargetSelector>,
    timeout: Option<Duration>,
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<usize> {
    let jobs = super::config::resolve_build_jobs(None, &prepared.effective_config)?;
    // The lock stays held until the tests have run.
    let (plan_graph, _built) =
        build_prepared(prepared, Some(selectors), false, color, jobs, reporter)?;
    let mut plan = cabin_test::plan_tests(
        &prepared.graph,
        &plan_graph,
        Some(&prepared.resolved_selection.packages),
    );
    super::test::populate_test_env_overlay(
        &mut plan,
        &prepared.graph,
        &plan_graph,
        &prepared.profile,
        &prepared.build_root,
        &prepared.build_dir,
    )?;
    let results = reporter.checked();
    let summary = cabin_test::run_tests(
        &plan,
        &cabin_test::TestRunOptions {
            args: Vec::new(),
            jobs: NonZeroUsize::MIN,
            timeout,
            runner: prepared.runner.clone(),
        },
        &mut cabin_test::StreamingSink {
            stdout: results.out(),
            stderr: results.err(),
        },
    )?;
    if !summary.all_passed() {
        bail!(
            "{} of {} consumer tests failed",
            summary.failed(),
            summary.total()
        );
    }
    Ok(summary.total())
}

/// The directory of the consumer tests that verify `staged`: `chosen`,
/// or a port's `tests`, from beside the manifest staging packaged, which
/// a symlink to it does not move.  `None` when a build alone verifies it.
pub(super) fn consumer_tests(
    staged: &StagedPackage,
    manifest_path: &Path,
    chosen: Option<&Path>,
) -> Result<Option<std::path::PathBuf>> {
    let port = staged.metadata.upstream.is_some();
    let Some(tests) = chosen.or(port.then_some(Path::new("tests"))) else {
        return Ok(None);
    };
    Ok(Some(
        cabin_fs::canonicalize(manifest_path)
            .with_context(|| format!("failed to resolve {}", manifest_path.display()))?
            .parent()
            .expect("a manifest path names a file")
            .join(tests),
    ))
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let to = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::term_verbosity::Checked;

    /// A held write that replaying lost fails the verification first,
    /// with the code it has when written as it is made.
    #[test]
    fn a_lost_write_comes_first_with_its_code() {
        for (by, code) in [
            (Checked::Reporter, Some(cabin_diagnostics::code::TEST_ERROR)),
            (Checked::Diagnostic, None),
        ] {
            for verified in [Ok(()), Err(anyhow::anyhow!("failed"))] {
                let written = Err((by, std::io::Error::other("full")));
                let error = replayed(verified, written, || "lost".to_owned()).unwrap_err();
                assert_eq!(error.to_string(), "lost");
                assert_eq!(crate::error_rendering::error_code(&error).as_deref(), code);
            }
        }
        let failed = replayed::<()>(Err(anyhow::anyhow!("failed")), Ok(()), String::new);
        assert_eq!(failed.unwrap_err().to_string(), "failed");
    }
}
