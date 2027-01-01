//! Build-output garbage collection: the automatic collection after a
//! build that starts a new active day, and `cabin clean --gc`.  The
//! policy and its safety rules live in [`cabin_build::gc`].

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use cabin_build::gc::{
    BuildDirLock, CollectReport, CollectRequest, GcError, Policy, Reason, collect,
};
use cabin_build::owner;

use crate::cli::term_verbosity::Reporter;

/// How long an automatic collection may remove files before it leaves
/// the rest to the next build.
const AUTO_BUDGET: Duration = Duration::from_secs(1);

/// The `[gc]` settings in effect.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GcSettings {
    pub auto: bool,
    pub policy: Policy,
}

impl GcSettings {
    pub(crate) fn from_config(config: &cabin_config::EffectiveConfig) -> Self {
        let defaults = Policy::default();
        Self {
            auto: config.gc.auto.as_ref().is_none_or(|auto| auto.value),
            policy: Policy {
                max_age: config
                    .gc
                    .max_age
                    .as_ref()
                    .map_or(defaults.max_age, |v| v.value),
                max_size: config.gc.max_size.as_ref().map(|v| v.value),
            },
        }
    }
}

fn wait_message(reporter: Reporter) -> impl FnOnce() {
    move || {
        reporter.status(
            "Blocking",
            format_args!("waiting for file lock on build directory"),
        );
    }
}

/// Lock `build_root` for using its outputs as the workspace at
/// `workspace_root`, recording that workspace as its owner if the
/// directory is new (see [`cabin_build::owner`]).
///
/// # Errors
/// Refuses a build directory another workspace owns, or one holding
/// subdirectories but no owner record.
pub(crate) fn lock_shared(
    build_root: &Path,
    workspace_root: &Path,
    reporter: Reporter,
) -> Result<BuildDirLock> {
    let lock = BuildDirLock::shared(build_root, wait_message(reporter))?;
    // A claim runs under the lock held exclusively, so while this one is
    // held shared the record cannot change.
    match owner::owner(build_root, workspace_root)? {
        owner::Owner::This => return Ok(lock),
        owner::Owner::Nobody => drop(lock),
    }
    // The same process cannot take the lock exclusively while it holds
    // it shared.
    {
        let _claiming = BuildDirLock::exclusive(build_root, wait_message(reporter))?;
        owner::claim(build_root, workspace_root)?;
    }
    Ok(BuildDirLock::shared(build_root, wait_message(reporter))?)
}

/// Lock the output tree of one profile and platform, `profile_dir`,
/// creating it if needed, while writing its Ninja files or compile
/// database and running Ninja or clang-tidy on them.  Two Ninja runs on
/// one tree would link one output twice, corrupt `.ninja_log`, or run one
/// build's Ninja on the other's `build.ninja`, so commands using one tree
/// take turns; other profiles and `--target` platforms have trees of their
/// own.
///
/// Take it only while holding the build directory's lock shared (see
/// [`lock_shared`]), and release it first: then no process holds or waits
/// on it while a `cabin clean`, holding that lock exclusively, removes the
/// tree with its lock file.  A finished build
/// ([`Built`](crate::cli::ninja::Built)) no longer holds it, so a `cabin`
/// that a program of that build runs can build the tree.
pub(crate) fn lock_tree(profile_dir: &Path, reporter: Reporter) -> Result<BuildDirLock> {
    Ok(BuildDirLock::exclusive(
        profile_dir,
        wait_message(reporter),
    )?)
}

/// Lock `build_root` for removing outputs of the workspace at
/// `workspace_root`.
///
/// # Errors
/// Refuses, rather than wait forever, a build directory that
/// `CABIN_BUILD_DIRS_IN_USE` lists, which a `cabin` command this process
/// runs under keeps in use until this process exits, one another
/// workspace owns, and one holding subdirectories but no owner record.
pub(crate) fn lock_exclusive(
    build_root: &Path,
    workspace_root: &Path,
    reporter: Reporter,
) -> Result<BuildDirLock> {
    if let Some(dirs) = std::env::var_os(cabin_env::CABIN_BUILD_DIRS_IN_USE) {
        let root = cabin_fs::canonicalize_or_input(build_root);
        if dirs
            .to_string_lossy()
            .lines()
            .any(|dir| cabin_fs::canonicalize_or_input(dir) == root)
        {
            anyhow::bail!(
                "refusing to remove outputs under {}: the `cabin run` or `cabin test` this command runs under keeps them in use until this command exits; remove them after that command finishes, or use another build directory",
                build_root.display()
            );
        }
    }
    let lock = BuildDirLock::exclusive(build_root, wait_message(reporter))?;
    // Another workspace may have claimed the directory while this
    // command waited.
    owner::owner(build_root, workspace_root)?;
    Ok(lock)
}

/// Record that the plan's products are in use.  Fails the command when
/// the record cannot be written: an unrecorded use could let a later
/// collection treat the outputs as unused.
/// Returns whether a collection is due.
pub(crate) fn record_use(build_root: &Path, plan_graph: &cabin_build::BuildGraph) -> Result<bool> {
    let today = cabin_build::gc::today();
    let products = cabin_ninja::writer::plan_products(plan_graph);
    cabin_build::gc::record_use(build_root, products, today).with_context(|| {
        format!(
            "failed to record the use of build outputs under {}",
            build_root.display()
        )
    })
}

/// An automatic collection that came due, run once the command no
/// longer uses its outputs (see [`crate::cli::ninja::Built`]).
pub(crate) struct DueCollection {
    build_root: PathBuf,
    workspace_root: PathBuf,
    package_roots: Vec<PathBuf>,
    protected_source_paths: Vec<PathBuf>,
    policy: Policy,
    reporter: Reporter,
}

impl DueCollection {
    pub(crate) fn new(
        build_root: &Path,
        graph: &cabin_workspace::PackageGraph,
        policy: Policy,
        reporter: Reporter,
    ) -> Self {
        Self {
            build_root: build_root.to_path_buf(),
            workspace_root: graph.root_dir.clone(),
            package_roots: graph
                .packages
                .iter()
                .map(|pkg| pkg.manifest_dir.clone())
                .collect(),
            protected_source_paths: crate::cli::clean::clean_protected_source_paths(graph),
            policy,
            reporter,
        }
    }

    /// Collect unused outputs unless another process is using the build
    /// directory.  Never fails the command: a problem is a warning, and
    /// an unusable build directory is noted only under `-v`.
    pub(crate) fn run(&self, lock: &BuildDirLock) {
        let (policy, reporter) = (self.policy, self.reporter);
        let request = CollectRequest {
            build_dir: &self.build_root,
            workspace_root: &self.workspace_root,
            package_roots: &self.package_roots,
            protected_source_paths: &self.protected_source_paths,
            policy,
            dry_run: false,
            time_limit: Some(AUTO_BUDGET),
        };
        match lock.try_exclusive(|| collect(&request)) {
            Ok(Some(Ok(report))) => {
                print_summary(&report, policy, false, reporter);
                warn_about(&report, policy, reporter);
                if let Some(failed) = describe_failures(&report) {
                    reporter.warning(format_args!("{failed}"));
                }
                if report.incomplete {
                    reporter.verbose(format_args!(
                        "cabin: stopped collecting unused build outputs after {}s; the next build continues",
                        AUTO_BUDGET.as_secs()
                    ));
                }
            }
            Ok(None) => reporter.verbose(format_args!(
                "cabin: did not collect unused build outputs: {} is in use by another process, or its file system has no file locks",
                self.build_root.display()
            )),
            Ok(Some(Err(GcError::UnsafeBuildDir(err)))) => reporter.verbose(format_args!(
                "cabin: did not collect unused build outputs: {err}"
            )),
            Ok(Some(Err(err))) | Err(err) => reporter.warning(format_args!(
                "could not collect unused build outputs: {:#}",
                anyhow::Error::new(err)
            )),
        }
    }
}

/// `cabin clean --gc`.
pub(crate) fn clean_gc(request: &CollectRequest<'_>, reporter: Reporter) -> Result<()> {
    let build_dir = request.build_dir;
    if !build_dir.exists() {
        reporter.status(
            "Removed",
            format_args!(
                "nothing under {} (build directory does not exist)",
                build_dir.display()
            ),
        );
        return Ok(());
    }
    // Refuse an unsafe directory before the lock file is created in it,
    // and, even for a dry run, one this workspace may not use.
    cabin_build::gc::validate_build_dir(request)?;
    owner::owner(build_dir, request.workspace_root)?;
    // A dry run only reads, and writes nothing - not even the lock file.
    let _lock = if request.dry_run {
        None
    } else {
        Some(lock_exclusive(build_dir, request.workspace_root, reporter)?)
    };
    let report = collect(request)?;
    if report.collected.is_empty() {
        reporter.status(
            "Removed",
            format_args!(
                "nothing under {}{}",
                build_dir.display(),
                if request.dry_run { " (dry-run)" } else { "" }
            ),
        );
    } else {
        print_summary(&report, request.policy, request.dry_run, reporter);
    }
    if request.dry_run {
        for collected in &report.collected {
            outln!(
                "  {} ({})",
                cabin_core::escape_control_chars(&collected.path.display().to_string()),
                describe(collected.reason)
            )?;
        }
    }
    warn_about(&report, request.policy, reporter);
    if let Some(failed) = describe_failures(&report) {
        anyhow::bail!(failed);
    }
    Ok(())
}

fn describe_failures(report: &CollectReport) -> Option<String> {
    let (path, err) = report.failed.first()?;
    Some(format!(
        "could not remove {} unused build output{}; first: {}: {err}",
        report.failed.len(),
        crate::plural(report.failed.len()),
        path.display()
    ))
}

fn print_summary(report: &CollectReport, policy: Policy, dry_run: bool, reporter: Reporter) {
    if report.collected.is_empty() {
        return;
    }
    let count = report.collected.len();
    let by_size = report
        .collected
        .iter()
        .filter(|c| c.reason == Reason::SizeBudget)
        .count();
    let why = match (by_size, policy.max_size) {
        (0, _) | (_, None) => format!("unused for over {} active days", policy.max_age),
        (n, Some(budget)) if n == count => {
            format!("to fit the {} size budget", human_bytes(budget))
        }
        (_, Some(budget)) => format!(
            "unused for over {} active days or to fit the {} size budget",
            policy.max_age,
            human_bytes(budget)
        ),
    };
    reporter.status(
        "Removed",
        format_args!(
            "{count} build output{} {why}, {}{}",
            crate::plural(count),
            human_bytes(report.collected_bytes()),
            if dry_run {
                " (dry-run; re-run without --dry-run to apply)"
            } else {
                ""
            }
        ),
    );
}

fn warn_about(report: &CollectReport, policy: Policy, reporter: Reporter) {
    if report.unreadable > 0 {
        reporter.warning(format_args!(
            "skipped {} unreadable build-output usage record{}; the outputs they list are kept",
            report.unreadable,
            crate::plural(report.unreadable)
        ));
    }
    if let (Some(retained), Some(budget)) = (report.retained_bytes, policy.max_size)
        && retained > budget
    {
        reporter.warning(format_args!(
            "build outputs used in the last two active days take {}, more than the {} size budget; they are kept",
            human_bytes(retained),
            human_bytes(budget)
        ));
    }
}

fn describe(reason: Reason) -> String {
    match reason {
        Reason::Unused { days } => format!("unused for {days} active days"),
        Reason::SizeBudget => "size budget".to_owned(),
    }
}

/// `1.5 MiB`-style rendering of a logical size.
pub(super) fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}
