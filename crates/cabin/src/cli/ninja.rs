//! Orchestration for invoking Ninja and post-processing its output.
//!
//! The build planner (`cabin-build`) writes a Ninja file; this
//! module spawns Ninja against it, tees the child's stdout/stderr
//! through the user's terminal while capturing every byte for
//! post-failure diagnostics, and emits the cargo-style
//! `Compiling <pkg> v<ver>` headers off Ninja's `[N/M] …` progress
//! lines.  When Ninja exits non-zero,
//! [`emit_link_diagnostic_if_applicable`] inspects the captured
//! streams and prints a one-shot link-failure hint when the
//! recognizable shape is present.
//!
//! Shared by `cabin build` / `cabin check` (in `crate::cli::build`),
//! `cabin run` (in [`crate::cli::run`]), and `cabin test` (in
//! [`crate::cli::test`]) so each command renders Ninja output the same
//! way.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Context as _;

use crate::cli::term_verbosity::Reporter;

/// Outcome of one [`run_ninja`] invocation.  `stdout` and `stderr`
/// hold every line the child wrote, including the lines the verbosity
/// filter kept off the terminal, so post-failure diagnostics (e.g.
/// [`cabin_build::link_diagnostics::diagnose`]) have something
/// to parse.
///
/// Ninja sends *all* of a failed action's output - the
/// `FAILED:` banner, the recreated command line, and the
/// compiler/linker diagnostics - to stdout, not stderr.
/// Link diagnostics therefore parse stdout, not only stderr.
pub(crate) struct NinjaRun {
    pub status: std::process::ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

/// Path to the running `cabin` executable, which the generated Ninja
/// rules invoke as `cabin stamp` (syntax check), `cabin recreate`
/// (archive), `cabin discard` (link), and `cabin depfile` or
/// `cabin gcc-depfile` (header tracking). See [`crate::stamp`]. Falls back to
/// the bare name `cabin` (resolved via `PATH`) only if the current-exe
/// lookup fails, which should not happen in practice.
pub(crate) fn check_stamp_runner() -> std::path::PathBuf {
    std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("cabin"))
}

/// Whether to overlay the *auto-discovered* MSVC install's
/// `INCLUDE` / `LIB` / `PATH` onto the Ninja child. `cxx_kind` is the
/// detected compiler family.
///
/// - `clang-cl` ships no CRT/SDK headers of its own, so it *always*
///   borrows an installed MSVC toolset's `INCLUDE` / `LIB` / `PATH`,
///   however it was spelled - apply the discovered overlay unconditionally
///   for it.  Otherwise a pinned `clang-cl` path would reach the `Path`
///   arm, which never matches it (a `clang-cl.exe` is never the
///   discovered `cl.exe`), and the same compiler would build or fail
///   depending on whether it was named or pathed.  `clang-cl` therefore
///   uses Cabin's discovered toolset rather than its own auto-probe.
/// - A bare-name / auto-discovered compiler *is* the discovered install,
///   so its overlay is the right environment - apply it.
/// - An explicitly pinned `cl` path takes the overlay only when it is the
///   discovered install.  Unlike `clang-cl`, `cl.exe` *is* a complete
///   toolset, so a separately discovered install could be a different
///   Visual Studio toolset whose headers/libs must not be mixed into the
///   user's chosen compiler.  But when the pinned path *is* the discovered
///   install - the common case on Windows outside a Developer Command
///   Prompt - the compile still needs that install's
///   `INCLUDE` / `LIB` / `PATH`, so apply it there too.
///
/// The overlay only ever has an effect when an install was discovered
/// (Windows, outside an activated environment - see
/// [`cabin_toolchain::msvc_environment`]); inside a Developer Command
/// Prompt it is a no-op, so this never overrides a deliberately activated
/// toolset. (`VSLANG` is applied regardless.)
pub(crate) fn discovered_msvc_install_applies(
    toolchain: &cabin_core::ResolvedToolchain,
    lead_kind: cabin_core::CompilerKind,
) -> bool {
    if lead_kind == cabin_core::CompilerKind::ClangCl {
        return true;
    }
    let lead = toolchain.lead();
    match &lead.spec {
        cabin_core::ToolSpec::Name(_) => true,
        cabin_core::ToolSpec::Path(_) => {
            cabin_toolchain::path_is_discovered_msvc_cl(lead.path.as_std_path())
        }
    }
}

/// What the build's commands run with over Cabin's own environment.
///
/// Only an MSVC build graph gets the MSVC environment overlay
/// (`VSLANG`, and the auto-discovered `INCLUDE` / `LIB` / `PATH`).
/// A GNU-style toolchain on Windows must run in the environment it
/// was resolved under: overlaying MSVC headers/libs and PATH could
/// silently switch `clang++` / `g++` to MSVC behavior while Cabin is
/// still emitting `.a` archives and GNU link lines.  Empty (a no-op)
/// off Windows.  See `cabin_toolchain::msvc_environment`.
pub(crate) fn msvc_overlay(
    req: &NinjaInvocationRequest<'_>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    if req.plan_graph.dialect == cabin_build::Dialect::Msvc {
        cabin_toolchain::msvc_environment(discovered_msvc_install_applies(
            req.toolchain,
            req.detection.lead().identity.kind,
        ))
    } else {
        Vec::new()
    }
}

/// The lines of `reader`, without their line endings.  One that is not
/// UTF-8, such as a compiler quoting a source in another encoding, is
/// decoded with replacement characters, and the lines after it still
/// come.
fn lossy_lines(reader: impl std::io::BufRead) -> impl Iterator<Item = String> {
    reader.split(b'\n').map_while(Result::ok).map(|mut line| {
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        String::from_utf8_lossy(&line).into_owned()
    })
}

/// A relayed line as the terminal gets it: its control characters
/// escaped.  With `color`, which is what `CLICOLOR_FORCE` asks of
/// Ninja, color sequences (`ESC [`, digits and semicolons, `m`) pass
/// too, and a line that passed one ends with a reset.  GCC follows
/// each with `ESC [ K` (erase to the end of the line), which is then
/// dropped.
fn terminal_line(line: &str, color: bool) -> String {
    let escape = cabin_core::escape_control_chars_keeping_lines;
    if !color {
        return escape(line);
    }
    let mut out = String::new();
    let mut pieces = line.split("\u{1b}[");
    let mut pending = pieces.next().unwrap_or_default().to_owned();
    let mut colored = false;
    for piece in pieces {
        let parameters = piece
            .find(|c: char| !(c.is_ascii_digit() || c == ';'))
            .unwrap_or(piece.len());
        if piece[parameters..].starts_with('m') {
            out += &escape(&pending);
            out += "\u{1b}[";
            out += &piece[..=parameters];
            piece[parameters + 1..].clone_into(&mut pending);
            colored = true;
        } else if let Some(rest) = piece.strip_prefix('K') {
            pending += rest;
        } else {
            pending += "\u{1b}[";
            pending += piece;
        }
    }
    out += &escape(&pending);
    if colored {
        out += "\u{1b}[m";
    }
    out
}

/// Run Ninja and filter its housekeeping lines (`ninja: Entering
/// directory …`, `ninja: no work to do.`, `[N/M] …` progress)
/// so the default surface stays terse.  Compiler warnings, errors,
/// and any non-housekeeping line from Ninja or the toolchain pass
/// through on stderr (Ninja funnels each action's own
/// stdout/stderr onto its stdout stream).  What they
/// quote can come from any source or manifest of the build, so every
/// line reaches the terminal as [`terminal_line`] spells it; the
/// returned [`NinjaRun`] holds it decoded by [`lossy_lines`].
///
/// Verbose mode (`-v` / `-vv`) keeps every line; the `Compiling`
/// banners still print, interleaved with Ninja's output.
#[tracing::instrument(level = "info", skip_all)]
pub(crate) fn run_ninja(
    cmd: &mut std::process::Command,
    profile_build_root: &std::path::Path,
    reporter: Reporter,
    graph: &cabin_workspace::PackageGraph,
    plan_graph: &cabin_build::BuildGraph,
    announced: &mut HashSet<String>,
) -> std::io::Result<NinjaRun> {
    use std::io::{BufReader, Write as _};
    use std::process::Stdio;

    let keep_ninja_chatter = reporter.verbosity().shows_verbose();

    // Each `[N/M] …` progress line is attributed to its package by
    // the `packages/` segment of its output path (see
    // `planned_package_of`), and the `Compiling` banner prints the
    // first time a package shows up.  A package with no actions
    // (e.g. header-only) therefore never gets a banner.
    let pkg_by_name: HashMap<&str, &cabin_workspace::WorkspacePackage> = graph
        .packages
        .iter()
        .map(|pkg| (pkg.package.name.as_str(), pkg))
        .collect();
    // Non-UTF-8 build roots fall back to the unanchored search;
    // the planner rejects non-UTF-8 paths long before Ninja runs.
    // The search wants `/`, and the planner uses native separators.
    let profile_root = profile_build_root
        .to_str()
        .map(|root| root.replace(std::path::MAIN_SEPARATOR, "/"));

    // Ninja's own rule for keeping colors when its output is a pipe.
    let color = std::env::var_os("CLICOLOR_FORCE").is_some_and(|force| force != "0");

    let mut child = cmd
        .stdout(Stdio::piped())
        // Streamed to the terminal and captured (see `NinjaRun`).
        .stderr(Stdio::piped())
        .spawn()?;

    let stderr_thread = child.stderr.take().map(|stderr| {
        // Locked a line at a time: the other stream of the child is
        // bound for stderr too.
        let mut sink = reporter.err();
        std::thread::spawn(move || {
            let mut captured = String::new();
            for line in lossy_lines(BufReader::new(stderr)) {
                let _ = writeln!(sink, "{}", terminal_line(&line, color));
                captured.push_str(&line);
                captured.push('\n');
            }
            captured
        })
    });

    let mut captured_stdout = String::new();
    if let Some(stdout) = child.stdout.take() {
        let mut sink = reporter.err();
        for line in lossy_lines(BufReader::new(stdout)) {
            captured_stdout.push_str(&line);
            captured_stdout.push('\n');
            if let Some(path) = ninja_progress_path(&line) {
                let path = path.replace(std::path::MAIN_SEPARATOR, "/");
                if let Some((pkg_name, pkg)) =
                    planned_package_of(&path, profile_root.as_deref(), plan_graph)
                        .and_then(|name| pkg_by_name.get(name).map(|pkg| (name, *pkg)))
                    && announced.insert(pkg_name.to_owned())
                {
                    announce_compiling(reporter, pkg);
                }
                if keep_ninja_chatter {
                    let _ = writeln!(sink, "{}", terminal_line(&line, color));
                }
                continue;
            }
            if is_ninja_chatter(&line) {
                if keep_ninja_chatter {
                    let _ = writeln!(sink, "{}", terminal_line(&line, color));
                }
                continue;
            }
            let _ = writeln!(sink, "{}", terminal_line(&line, color));
        }
    }
    let status = child.wait()?;
    let stderr = stderr_thread
        .and_then(|t| t.join().ok())
        .unwrap_or_default();
    Ok(NinjaRun {
        status,
        stdout: captured_stdout,
        stderr,
    })
}

/// Inspect Ninja's captured output after a non-zero exit and, if
/// it looks like a recognizable link failure or missing header, print
/// a one-shot `help:` block to stderr pointing the user at the missing
/// `deps =` entry.
///
/// Quiet on inputs that don't look like link failures - the
/// diagnostic is purely additive, never replaces the underlying
/// Ninja error.  Failures inside the diagnostic itself (e.g. a
/// package name in the link error that isn't in the loaded
/// graph) silently do nothing rather than spew on top of the
/// real error.
pub(crate) fn emit_link_diagnostic_if_applicable(run: &NinjaRun, req: &NinjaInvocationRequest<'_>) {
    use cabin_build::link_diagnostics::{TargetDepInfo, diagnose, render};

    let graph = req.graph;
    let plan_graph = req.plan_graph;
    let include_dev_for = req.dev_for;

    // The failing action's output is on stdout (see `NinjaRun`);
    // parse both captured streams.
    let combined = if run.stderr.is_empty() {
        run.stdout.clone()
    } else if run.stdout.is_empty() {
        run.stderr.clone()
    } else {
        format!("{}\n{}", run.stdout, run.stderr)
    };

    let lookup = |pkg_name: &str, target_name: &str| -> Option<TargetDepInfo> {
        // A candidate reading only counts when the package was part
        // of this plan: the failing path came out of this plan's
        // Ninja file, so an unplanned bare member named like a
        // scope must not absorb the failure.
        if !plan_graph.planned_packages.contains(pkg_name)
            && !plan_graph.build_context_packages.contains(pkg_name)
        {
            return None;
        }
        let pkg_idx = graph.index_of(pkg_name)?;
        let wp = &graph.packages[pkg_idx];
        let target = wp
            .package
            .targets
            .iter()
            .find(|t| t.name.as_str() == target_name)?;
        // Mirror the planner's active-edge filter so
        // the hint only points at deps that would
        // appear on the link command for this invocation:
        //
        // * Skip cfg-gated entries that do not match the build's
        //   platform - they never reach its link command.
        // * Skip `[dev-dependencies]` unless the owning package
        //   activated them for this invocation
        //   (`cabin test` populates `include_dev_for` with the
        //   selected test runners; ordinary builds leave it
        //   empty, matching the loader's policy) and the target
        //   is a `test` or `example`, the only kinds that may
        //   list one.
        // * Skip `optional = true` entries whose features are
        //   not enabled by the current resolution - suggesting
        //   "add this to target.deps" for a disabled optional
        //   dep would not change the link command.
        let dev_active = include_dev_for.contains(pkg_name) && target.kind.is_dev_only();
        let features = req.feature_resolution.for_package(pkg_idx);
        let package_deps: BTreeMap<String, String> = wp
            .package
            .dependencies
            .iter()
            .filter(|d| {
                if !d.matches_platform(req.platform) {
                    return false;
                }
                let kind_active = d.kind == cabin_core::DependencyKind::Normal
                    || (dev_active && d.kind == cabin_core::DependencyKind::Dev);
                if !kind_active {
                    return false;
                }
                if d.optional && !features.enabled_optional_deps.contains(d.name.as_str()) {
                    return false;
                }
                true
            })
            .map(|d| {
                (
                    d.name.as_str().to_owned(),
                    d.kind.manifest_table(d.condition.as_ref()),
                )
            })
            .collect();
        // `target.deps` entries are either a bare name (same-package
        // target or a library-like target of a dependency package)
        // or a qualified `package:target` reference.  We only care
        // about whether the *package* appears, so the suffix gets
        // stripped.
        let target_deps: BTreeSet<String> = target
            .deps
            .iter()
            .map(|d| {
                d.reference
                    .split_once(':')
                    .map_or(d.reference.as_str(), |(pkg, _)| pkg)
                    .to_owned()
            })
            .collect();
        Some(TargetDepInfo {
            package_deps,
            target_deps,
        })
    };

    if let Some(diag) = diagnose(&combined, req.plan_graph.dialect, lookup) {
        req.reporter.help(&render(&diag));
    }
}

/// After a failed build against a configured sysroot, probe whether a
/// minimal program builds against it with each link driver and the
/// flags the plan uses, so a sysroot that compiles but cannot link
/// reads as such rather than as the package's own error.  Quiet when
/// the probe builds or cannot run, like the link hint.
fn emit_sysroot_diagnostic(req: &NinjaInvocationRequest<'_>, profile_build_root: &std::path::Path) {
    use cabin_build::BuildAction;
    use cabin_toolchain::{Answer, Check, Execution, ProbeRequest, ProbeToolchain, Step};

    // Ninja runs every command from the profile root.
    let Some(dir) = camino::Utf8Path::from_path(profile_build_root) else {
        return;
    };
    let actions = &req.plan_graph.actions;
    let mut probed = BTreeSet::new();
    for (link, sysroot) in actions.iter().filter_map(|action| match action {
        BuildAction::Link(link) => link.sysroot.as_ref().map(|sysroot| (link, sysroot)),
        _ => None,
    }) {
        if !probed.insert(&link.linker) {
            continue;
        }
        let Some(compile) = actions.iter().find_map(|action| match action {
            // The target context's compile, not a build-context one.
            BuildAction::Compile(compile)
                if compile.compiler == link.linker && compile.sysroot.as_ref() == Some(sysroot) =>
            {
                Some(compile)
            }
            _ => None,
        }) else {
            continue;
        };
        let toolchain = ProbeToolchain {
            dialect: req.plan_graph.dialect,
            clang_cl: compile.clang_cl,
            compiler: &link.linker,
            target: link.target.as_deref(),
            sysroot: Some(sysroot),
            env: &[],
            dir,
            execution: Execution::Unavailable,
        };
        let request = ProbeRequest {
            standard: compile.standard,
            gnu_extensions: compile.gnu_extensions,
            check: Check::Links("int main(void) { return 0; }\n".to_owned()),
            // Not to write over the files this compile kept.
            arguments: cabin_build::saved_temps::arguments_without_name(compile.clone()),
            link_flags: link.arguments.clone(),
            link_libs: Vec::new(),
        };
        let answer = cabin_toolchain::probe(&toolchain, &request, &cabin_toolchain::ProcessRunner);
        let language = compile.standard.language().human_label();
        let sysroot = &sysroot.path;
        match answer {
            Ok(Answer::No { step, output }) => {
                let outcome = if step == Step::Compile {
                    format!("does not compile against the configured sysroot {sysroot}")
                } else {
                    format!("compiles against the configured sysroot {sysroot} but does not link")
                };
                req.reporter.help(&format!(
                    "a minimal {language} program {outcome}:\n{}",
                    output.trim_end()
                ));
            }
            Ok(_) => {}
            Err(error) => {
                let error = anyhow::Error::new(error);
                tracing::debug!(error = %format_args!("{error:#}"), "the sysroot probe could not run");
            }
        }
    }
}

/// Emit the cargo-style `Compiling <name> v<ver> (<dir>)`
/// header for a single package.  Local packages render their
/// manifest directory in parentheses; registry packages drop
/// the path because the workspace user did not bring them in
/// by hand.
fn announce_compiling(reporter: Reporter, pkg: &cabin_workspace::WorkspacePackage) {
    let name = pkg.package.name.as_str();
    let version = &pkg.package.version;
    match pkg.kind {
        cabin_workspace::PackageKind::Local => {
            reporter.status(
                "Compiling",
                format_args!("{} v{} ({})", name, version, pkg.manifest_dir.display()),
            );
        }
        cabin_workspace::PackageKind::Registry => {
            reporter.status("Compiling", format_args!("{name} v{version}"));
        }
    }
}

/// Return true for lines that are pure Ninja housekeeping:
/// `Entering directory` and `no work to do.`.  Progress lines
/// (`[N/M] …`) are recognized separately by [`ninja_progress_path`].
fn is_ninja_chatter(line: &str) -> bool {
    line == "ninja: no work to do." || line.starts_with("ninja: Entering directory")
}

/// Parse a Ninja `[<finished>/<total>] <action> <path>` progress
/// line.  Returns the trailing `<path>` slice on a successful
/// match, or `None` for any other input.  Both progress numbers
/// must be non-empty decimal integers.
fn ninja_progress_path(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('[')?;
    let (finished, rest) = rest.split_once('/')?;
    if finished.is_empty() || !finished.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (total, after) = rest.split_once("] ")?;
    if total.is_empty() || !total.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // `after` is `<action> <path>`; the action token is the
    // single word the planner records as the description prefix
    // (`CXX`, `AR`, `LINK`, …), so the path starts immediately
    // after the first space.
    let (_action, path) = after.split_once(' ')?;
    Some(path)
}

/// Extract the owning package's name candidates from a
/// planner-emitted build path.  Every per-package artifact lives
/// under `<profile-dir>/packages/<name>/…` (target context) or
/// `<profile-dir>/build-machine/packages/<name>/…` (build context),
/// with a scoped package nested as `packages/<scope>/<name>/…` (see
/// [`cabin_build::layout::package_dir`]), so locating the first
/// `/packages/` segment after the profile build root yields the
/// candidates.  The parse alone cannot tell a scope
/// directory from a bare package directory, so both readings are
/// returned - bare (one component) first, scoped (two components
/// re-joined with `/`) second - and the caller picks whichever
/// matches a known package.  The search is anchored past
/// `profile_root` (when it prefixes the path) so a `packages/`
/// directory in the user's own build path - e.g. a project checked
/// out under `~/packages/` - cannot shadow the planner's
/// per-package segment.  Both candidates are `None` when the path
/// lacks the segment.  The flag reports whether the segment sits
/// under the build context's directory.
fn package_segment_candidates<'a>(
    path: &'a str,
    profile_root: Option<&str>,
) -> (bool, [Option<&'a str>; 2]) {
    const SEGMENT: &str = "/packages/";
    let search = profile_root
        .and_then(|root| path.strip_prefix(root))
        .unwrap_or(path);
    let Some(after) = search.find(SEGMENT) else {
        return (false, [None, None]);
    };
    let build_context =
        search[..after].rsplit('/').next() == Some(cabin_build::layout::BUILD_CONTEXT_DIR);
    let tail = &search[after + SEGMENT.len()..];
    let mut parts = tail.split('/');
    let first = parts.next().filter(|s| !s.is_empty());
    let second = parts.next().filter(|s| !s.is_empty());
    let scoped = match (first, second) {
        // Re-slice `tail` so the scoped candidate is one contiguous
        // `<scope>/<name>` borrow rather than an allocation.
        (Some(f), Some(s)) => Some(&tail[..f.len() + 1 + s.len()]),
        _ => None,
    };
    (build_context, [first, scoped])
}

/// The planned package owning the build path `path`: the bare
/// candidate first, the scoped one second (see
/// [`package_segment_candidates`]), each counted only when the plan
/// of the path's context builds it.  One plan never holds both a
/// bare package and a scope of the same name, so at most one
/// candidate qualifies; the two contexts are checked apart because
/// one context's bare package may share its name with the other's
/// scope.
fn planned_package_of<'a>(
    path: &'a str,
    profile_root: Option<&str>,
    plan_graph: &cabin_build::BuildGraph,
) -> Option<&'a str> {
    let (build_context, candidates) = package_segment_candidates(path, profile_root);
    let planned = if build_context {
        &plan_graph.build_context_packages
    } else {
        &plan_graph.planned_packages
    };
    candidates
        .into_iter()
        .flatten()
        .find(|candidate| planned.contains(*candidate))
}

/// Render the optional `-jN` token plus a trailing space for
/// the status line; empty when `jobs` is `None`.
pub(crate) fn ninja_jobs_echo(jobs: Option<cabin_core::BuildJobs>) -> String {
    match jobs {
        Some(j) => format!("-j{j} "),
        None => String::new(),
    }
}

thread_local! {
    static SHARING_THE_CPUS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` with each Ninja run it starts under a load limit
/// ([`ninja_load_arg`]; Ninja still starts a job when none runs): for
/// builds that run side by side, which would each run as many jobs as
/// alone.  Each run applies its own limit; Cabin sets no job limit
/// shared by them all.  Each build also fetches one package at a time.
pub(crate) fn sharing_the_cpus<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            SHARING_THE_CPUS.set(self.0);
        }
    }
    let _restore = Restore(SHARING_THE_CPUS.replace(true));
    f()
}

/// Whether this thread runs one of the builds of [`sharing_the_cpus`].
pub(crate) fn shares_the_cpus() -> bool {
    SHARING_THE_CPUS.get()
}

/// Ninja's load limit for a run on this thread ([`sharing_the_cpus`]):
/// the CPU count.  Ninja 1.12 and later start jobs only while the limit
/// is a whole one over the load.  On Windows the load is the CPUs busy,
/// zero when a run first looks, and, where Ninja counts the CPUs Cabin
/// does, never over their count; there the limit is just under one more,
/// so a run holds back once nearly every CPU is busy rather than with one
/// idle (on four CPUs the count itself held back above 75% busy and cost
/// a tenth of the time), and Ninja 1.11 and earlier, which compare the
/// load with the limit, never hold back.
fn ninja_load_arg() -> Option<String> {
    shares_the_cpus().then(|| {
        let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        if cfg!(windows) {
            format!("-l{cpus}.9")
        } else {
            format!("-l{cpus}")
        }
    })
}

fn ninja_verbose_echo(verbose: bool) -> &'static str {
    if verbose { "-v " } else { "" }
}

/// Ninja argv fragment: a single `-jN` token.  Backend-specific
/// conversion lives here, at the call site that spawns Ninja, rather
/// than in `cabin-core`'s [`cabin_core::BuildJobs`] model.
pub(crate) fn ninja_jobs_arg(jobs: cabin_core::BuildJobs) -> std::ffi::OsString {
    std::ffi::OsString::from(format!("-j{}", jobs.get()))
}

/// Inputs for [`invoke_ninja_and_report`]: everything needed to write
/// the Ninja files for a planned graph and drive Ninja to completion.
/// Shared by `cabin build` / `check` / `run` / `test`, each of which
/// does its own command-specific work once the build phase is done.
pub(crate) struct NinjaInvocationRequest<'a> {
    /// Resolved, absolute [`cabin_build::layout::platform_dir`] - the
    /// parent of the per-profile build root.
    pub build_dir: &'a std::path::Path,
    /// The build directory itself, which holds the build-directory lock
    /// and the usage catalog.
    pub build_root: &'a std::path::Path,
    /// Active build profile; its name selects the profile directory
    /// under `build_dir` and labels the `Finished` banner the caller
    /// prints.
    pub profile: &'a cabin_core::ResolvedProfile,
    /// Planned build graph to lower into `build.ninja` and
    /// `compile_commands.json`.
    pub plan_graph: &'a cabin_build::BuildGraph,
    /// Loaded workspace graph, used to attribute Ninja progress lines
    /// to packages and to render a link-failure hint.
    pub graph: &'a cabin_workspace::PackageGraph,
    /// Resolved toolchain, used to decide whether the discovered MSVC
    /// environment overlay applies.
    pub toolchain: &'a cabin_core::ResolvedToolchain,
    /// Detected toolchain: its C++ compiler family decides the MSVC
    /// environment overlay, and its tools' identities are what every
    /// Ninja edge depends on.
    pub detection: &'a cabin_core::ToolchainDetectionReport,
    /// The build context's own toolchain in a `--target` build, whose
    /// identities every Ninja edge depends on too.
    pub build_machine_detection: Option<&'a cabin_core::ToolchainDetectionReport>,
    /// Resolved feature graph, consumed by the link-failure hint.
    pub feature_resolution: &'a cabin_feature::FeatureResolution,
    /// The platform the build targets, consumed by the link-failure
    /// hint.
    pub platform: &'a cabin_core::TargetPlatform,
    /// Packages whose `[dev-dependencies]` are active for this
    /// invocation: empty for `build` / `run`, the selected runners for
    /// `test`.
    pub dev_for: &'a BTreeSet<String>,
    /// Located `ninja` executable.
    pub ninja: &'a std::path::Path,
    /// Parallelism for Ninja's `-j` flag, or `None` to let Ninja pick.
    pub jobs: Option<cabin_core::BuildJobs>,
    /// The `[gc]` settings: whether and how to collect unused outputs
    /// after the build.
    pub gc: crate::cli::gc::GcSettings,
    /// Whether the plan's sysroot was configured rather than detected,
    /// which a failed build probes.
    pub configured_sysroot: bool,
    pub reporter: Reporter,
}

/// A finished build: how long Ninja took, and the build-directory lock,
/// held shared for as long as the caller still uses the outputs (the
/// program `cabin run` starts, the tests `cabin test` runs).  A
/// collection that came due runs when this is dropped, once the outputs
/// are no longer in use: collecting takes the lock exclusively, which
/// releases it for a moment.
pub(crate) struct Built {
    pub elapsed: std::time::Duration,
    lock: cabin_build::gc::BuildDirLock,
    due: Option<crate::cli::gc::DueCollection>,
}

impl Drop for Built {
    fn drop(&mut self) {
        if let Some(due) = &self.due {
            due.run(&self.lock);
        }
    }
}

/// The locks a build holds while it writes and runs its Ninja files:
/// the profile directory's (see [`crate::cli::gc::lock_tree`]), released
/// first, and the build directory's, shared.
pub(crate) struct Locks {
    _tree: cabin_build::gc::BuildDirLock,
    build_dir: cabin_build::gc::BuildDirLock,
}

/// Relative search paths in a module probe must resolve exactly as they
/// do under Ninja, even on the first build of an empty output tree.
pub(super) fn lock_for_probes(
    graph: &cabin_workspace::PackageGraph,
    root: &std::path::Path,
    profile: &std::path::Path,
    reporter: Reporter,
) -> anyhow::Result<Option<Locks>> {
    let settings = graph
        .packages
        .iter()
        .flat_map(|p| &p.package.targets)
        .map(|t| &t.language);
    cabin_toolchain::needs_module_probe(settings)
        .then(|| lock_directories(graph, root, profile, reporter))
        .transpose()
}

pub(super) fn lock_directories(
    graph: &cabin_workspace::PackageGraph,
    root: &std::path::Path,
    profile: &std::path::Path,
    reporter: Reporter,
) -> anyhow::Result<Locks> {
    let build_dir = crate::cli::gc::lock_shared(root, &graph.root_dir, reporter)?;
    let tree = crate::cli::gc::lock_tree(profile, reporter)?;
    cabin_build_script::remove_unfinished(profile)?;
    Ok(Locks {
        _tree: tree,
        build_dir,
    })
}

/// Lock the build directory and the profile directory `req` builds in.
///
/// # Errors
/// What [`crate::cli::gc::lock_shared`] and
/// [`crate::cli::gc::lock_tree`] return.
pub(crate) fn lock(req: &NinjaInvocationRequest<'_>) -> anyhow::Result<Locks> {
    let profile_build_root = cabin_build::layout::profile_dir(req.build_dir, &req.profile.name);
    lock_directories(req.graph, req.build_root, &profile_build_root, req.reporter)
}

/// Write `build.ninja` + `compile_commands.json` for the planned graph
/// in the profile directory under `build_dir`, invoke Ninja there, and
/// surface a link-failure hint before bailing on a non-zero exit.  The
/// build directory is locked shared and the plan's products recorded as used
/// before Ninja runs, and the profile directory is locked until Ninja
/// exits, under `locks` when the caller took them already ([`lock`]);
/// after a successful
/// build that starts a new active day, unused outputs are collected when
/// the returned [`Built`] is dropped (see [`crate::cli::gc`]).  Returns
/// the wall-clock time the Ninja invocation took, for the caller's
/// cargo-style `Finished` banner, and the build directory's lock.
///
/// # Errors
/// Returns an error if the build directory cannot be locked, the use of
/// its outputs cannot be recorded, the build root cannot be created,
/// the Ninja files cannot be written, Ninja cannot be spawned, or Ninja
/// exits non-zero.
pub(crate) fn invoke_ninja_and_report(
    req: &NinjaInvocationRequest<'_>,
    locks: Option<Locks>,
) -> anyhow::Result<Built> {
    let locks = match locks {
        Some(locks) => locks,
        None => lock(req)?,
    };
    let (elapsed, collection_due) = write_and_run(req, "build.ninja", None)?;
    Ok(Built {
        elapsed,
        lock: locks.build_dir,
        due: (req.gc.auto && collection_due).then(|| {
            crate::cli::gc::DueCollection::new(
                req.build_root,
                req.graph,
                req.gc.policy,
                req.reporter,
            )
        }),
    })
}

/// Build only `targets` of the planned graph, with what they need: a
/// `step`, under the locks [`lock`] takes, of a build whose last one is
/// [`invoke_ninja_and_report`].  `compile_commands.json` is left to that
/// one, which plans every command.
///
/// The steps of a build plan different graphs, so each has a Ninja file
/// of its own.  In a shared one, every step would replace what the one
/// before it wrote, even in a build with nothing to do.
///
/// # Errors
/// As [`invoke_ninja_and_report`].
pub(crate) fn build_targets(
    req: &NinjaInvocationRequest<'_>,
    step: usize,
    targets: &[&camino::Utf8Path],
) -> anyhow::Result<()> {
    let manifest = cabin_build::layout::script_step_manifest(step);
    write_and_run(req, &manifest, Some(targets)).map(drop)
}

/// The variables through which `cl`, `clang-cl` and `link`, then GCC and
/// Clang, take search paths, options, the SDK and the oldest macOS to run
/// on.  `SOURCE_DATE_EPOCH` is not one: it is often set for each commit,
/// and would then rebuild everything each time.
const COMPILER_VARIABLES: [&str; 14] = [
    "INCLUDE",
    "EXTERNAL_INCLUDE",
    "LIB",
    "CL",
    "_CL_",
    "LINK",
    "_LINK_",
    "CPATH",
    "C_INCLUDE_PATH",
    "CPLUS_INCLUDE_PATH",
    "OBJC_INCLUDE_PATH",
    "LIBRARY_PATH",
    "SDKROOT",
    "MACOSX_DEPLOYMENT_TARGET",
];

/// Write the Ninja files, the graph to `manifest` below the profile
/// directory, and run Ninja on `targets`, or on the graph's defaults for
/// `None`, the build's last run, which also records the plan's products
/// as used.  Returns how long Ninja took and whether a collection is due.
fn write_and_run(
    req: &NinjaInvocationRequest<'_>,
    manifest: &str,
    targets: Option<&[&camino::Utf8Path]>,
) -> anyhow::Result<(std::time::Duration, bool)> {
    let profile_build_root = cabin_build::layout::profile_dir(req.build_dir, &req.profile.name);
    // Once locked, a new build directory holds the lock file, an entry
    // to tell its filesystem's case sensitivity by.
    cabin_build::validate_output_paths(req.plan_graph, &profile_build_root)?;
    let collection_due =
        targets.is_none() && crate::cli::gc::record_use(req.build_root, req.plan_graph)?;

    let ninja_file = profile_build_root.join(manifest);
    if let Some(dir) = ninja_file.parent() {
        std::fs::create_dir_all(dir).map_err(|source| cabin_ninja::NinjaError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
    }
    let stamp = profile_build_root.join(cabin_ninja::writer::TOOLCHAIN_STAMP);
    let ninja_env = msvc_overlay(req);
    let mut identity = req.detection.build_identity();
    // A Cabin without `BuildGraph::flag_stamps`, or with other ones, can build
    // in this directory and leave those of this Cabin as they are.  It writes
    // another number, or none, so the next build runs every edge.  A change
    // that adds or renames stamps has to raise the number.
    identity["stamps"] = 2.into();
    // No command names what a tool takes from these, so a change to one
    // rebuilds every edge, as a new compiler does.
    for key in COMPILER_VARIABLES {
        let value = ninja_env
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var_os(key));
        if let Some(value) = value {
            // The old top-level fields could contain lossy text, indistinguishable
            // from a literal replacement character. Serde encodes non-Unicode
            // OsStrings as tagged Unix bytes or Windows code units, distinct
            // from JSON strings. Neither conversion has a Verus specification.
            identity["environment"][key] = value
                .into_string()
                .map_or_else(serde_json::to_value, |text| Ok(text.into()))?;
        }
    }
    // A run that plans no build context (`cabin check`, a narrower
    // `-p`) keeps the last build machine identity rather than
    // rebuilding every edge.
    let build_machine = match req.build_machine_detection {
        Some(detection) => Some(detection.build_identity()),
        None => std::fs::read(&stamp)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|recorded| recorded.get("build_machine").cloned()),
    };
    if let Some(build_machine) = build_machine {
        identity["build_machine"] = build_machine;
    }
    let identity = serde_json::to_string_pretty(&identity)?;
    let ccmd_file = profile_build_root.join("compile_commands.json");
    // Rendering dominates both writes and neither file depends on the
    // other, so they render side by side.  The trace capture is scoped
    // to this thread, so the helper thread is handed its dispatcher.
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    let (ninja_changed, ccmd_changed) = std::thread::scope(|scope| {
        let ccmd = targets.is_none().then(|| {
            scope.spawn(|| {
                tracing::dispatcher::with_default(&dispatch, || {
                    cabin_ninja::write_compile_commands(&ccmd_file, req.plan_graph)
                })
            })
        });
        let ninja = cabin_ninja::write_build_ninja(
            &profile_build_root,
            &ninja_file,
            req.plan_graph,
            &check_stamp_runner(),
            &identity,
        );
        (
            ninja,
            ccmd.map(|ccmd| {
                ccmd.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            }),
        )
    });
    let written = [
        (&ninja_file, Some(ninja_changed?)),
        (&ccmd_file, ccmd_changed.transpose()?),
    ];

    // Implementation-detail status is verbose-only: under `-v` the
    // user sees which files Cabin wrote and how Ninja was invoked,
    // alongside Ninja's own raw banner.
    for (file, changed) in written {
        let Some(changed) = changed else { continue };
        if changed {
            req.reporter
                .verbose(format_args!("cabin: wrote {}", file.display()));
        } else {
            req.reporter
                .verbose(format_args!("cabin: {} is up to date", file.display()));
        }
    }
    if cfg!(windows) {
        let build_file = std::fs::read(&ninja_file)
            .with_context(|| format!("failed to read {}", ninja_file.display()))?;
        if !cabin_toolchain::ninja_reads_as_written(req.ninja, &build_file) {
            anyhow::bail!(
                "{} holds non-ASCII text, which the Ninja at {} does not read as UTF-8; use Ninja 1.11 or newer on Windows 10 version 1903 or newer, or keep paths and flags ASCII",
                ninja_file.display(),
                req.ninja.display()
            );
        }
    }
    // `cabin_build::module_tables` says why Ninja has to build these first.
    let named = targets.map(|targets| targets.iter().map(ToString::to_string).collect());
    let (tables, interfaces) = req.plan_graph.before_build(named);
    let build_started = std::time::Instant::now();
    let mut announced = HashSet::new();
    let mut run = |targets: Option<&[&camino::Utf8Path]>| {
        run_targets(
            req,
            &profile_build_root,
            manifest,
            &ninja_env,
            targets,
            &mut announced,
        )
    };
    // Windows limits the length of a command.
    for first in tables.chunks(50).chain(interfaces.chunks(50)) {
        let first: Vec<_> = first.iter().map(|path| path.as_path()).collect();
        run(Some(&first))?;
    }
    run(targets)?;
    Ok((build_started.elapsed(), collection_due))
}

/// Run Ninja once, as [`write_and_run`] does.
fn run_targets(
    req: &NinjaInvocationRequest<'_>,
    profile_build_root: &std::path::Path,
    manifest: &str,
    ninja_env: &[(std::ffi::OsString, std::ffi::OsString)],
    targets: Option<&[&camino::Utf8Path]>,
    announced: &mut HashSet<String>,
) -> anyhow::Result<()> {
    let ninja_verbose = req.reporter.verbosity().shows_verbose();
    let mut named = String::new();
    for target in targets.into_iter().flatten() {
        named.push(' ');
        named.push_str(target.as_str());
    }
    let jobs = if req.plan_graph.needs_one_job() {
        cabin_core::BuildJobs::new(1).ok()
    } else {
        req.jobs
    };
    let load = ninja_load_arg();
    req.reporter.verbose(format_args!(
        "cabin: invoking {} {}{}{}-C {} -f {manifest}{named}",
        req.ninja.display(),
        ninja_jobs_echo(jobs),
        load.as_ref()
            .map_or_else(String::new, |load| format!("{load} ")),
        ninja_verbose_echo(ninja_verbose),
        profile_build_root.display()
    ));

    let mut ninja_cmd = std::process::Command::new(req.ninja);
    ninja_cmd.envs(ninja_env.iter().map(|(name, value)| (name, value)));
    without_credentials(&mut ninja_cmd);
    if let Some(jobs) = jobs {
        ninja_cmd.arg(ninja_jobs_arg(jobs));
    }
    ninja_cmd.args(load);
    if ninja_verbose {
        ninja_cmd.arg("-v");
    }
    let ninja_log = crate::trace::NinjaLog::snapshot(profile_build_root);
    let build_started = std::time::Instant::now();
    ninja_cmd.arg("-C").arg(profile_build_root);
    ninja_cmd.args(["-f", manifest]);
    ninja_cmd.args(targets.into_iter().flatten());
    let run = run_ninja(
        &mut ninja_cmd,
        profile_build_root,
        req.reporter,
        req.graph,
        req.plan_graph,
        announced,
    )
    .with_context(|| format!("failed to invoke ninja at {}", req.ninja.display()))?;
    if let Some(ninja_log) = ninja_log {
        ninja_log.record(build_started);
    }
    if !run.status.success() {
        emit_link_diagnostic_if_applicable(&run, req);
        if req.configured_sysroot {
            emit_sysroot_diagnostic(req, profile_build_root);
        }
        anyhow::bail!("ninja exited with {}", run.status);
    }
    Ok(())
}

/// Registry credentials (the registry token and the GitHub Actions
/// OIDC request token) are Cabin's input, not the build backend's:
/// scrub them so Ninja and every compile / wrapper command it spawns
/// can never read them.
fn without_credentials(command: &mut std::process::Command) -> &mut std::process::Command {
    command
        .env_remove(cabin_env::CABIN_REGISTRY_TOKEN)
        .env_remove(cabin_env::ACTIONS_ID_TOKEN_REQUEST_TOKEN)
}

/// Runs a scan of the finished build again as Ninja did, and has it
/// write the files it reads to `list`.
pub(crate) fn rescan(
    req: &NinjaInvocationRequest<'_>,
    scan: &cabin_build::CompileAction,
    list: &camino::Utf8Path,
) -> std::io::Result<()> {
    let dialect = req.plan_graph.dialect;
    let scan = cabin_build::BuildAction::Compile(scan.clone());
    let response = format!("{list}.rsp");
    let (argv, contents) = cabin_driver::rescan_command(dialect, &scan, list.as_str(), &response)
        .map_err(std::io::Error::other)?;
    std::fs::write(&response, contents)?;
    let mut command = std::process::Command::new(&argv[0]);
    command.args(&argv[1..]);
    let output = without_credentials(&mut command)
        .envs(msvc_overlay(req))
        .current_dir(cabin_build::layout::profile_dir(
            req.build_dir,
            &req.profile.name,
        ))
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let text = [output.stdout, output.stderr].concat();
    Err(std::io::Error::other(
        String::from_utf8_lossy(&text).into_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_is_not_utf8_does_not_end_the_relay() {
        let lines: Vec<_> = lossy_lines(&b"a\r\n\xff\nb"[..]).collect();
        assert_eq!(lines, ["a", "\u{fffd}", "b"]);
    }

    #[test]
    fn a_relayed_line_passes_only_color_and_only_when_asked() {
        let colored = "\u{1b}[01;31m\u{1b}[Kerror:\u{1b}[m\u{1b}[K x\ty";
        assert_eq!(
            terminal_line(colored, true),
            "\u{1b}[01;31merror:\u{1b}[m x\ty\u{1b}[m"
        );
        assert_eq!(
            terminal_line(colored, false),
            "\\u{1b}[01;31m\\u{1b}[Kerror:\\u{1b}[m\\u{1b}[K x\ty"
        );
        assert_eq!(
            terminal_line("\u{1b}[8mgone", true),
            "\u{1b}[8mgone\u{1b}[m"
        );
        for color in [false, true] {
            assert_eq!(
                terminal_line("a\u{1b}[2Kb\u{1b}]0;t\u{7}\u{9b}1m\r", color),
                r"a\u{1b}[2Kb\u{1b}]0;t\u{7}\u{9b}1m\r"
            );
            assert_eq!(terminal_line("end\u{1b}[", color), r"end\u{1b}[");
            assert_eq!(terminal_line("\u{1b}[?25l", color), r"\u{1b}[?25l");
        }
    }

    /// Only runs sharing the CPUs get a load limit: the CPU count, on
    /// Windows just under one more.
    #[test]
    fn runs_sharing_the_cpus_hold_back_jobs_under_load() {
        let cpus = std::thread::available_parallelism().unwrap();
        let limit = if cfg!(windows) {
            format!("-l{cpus}.9")
        } else {
            format!("-l{cpus}")
        };
        assert_eq!(ninja_load_arg(), None);
        assert_eq!(sharing_the_cpus(ninja_load_arg), Some(limit));
        assert_eq!(ninja_load_arg(), None);
    }
    use cabin_core::{
        CompilerKind, ResolvedTool, ResolvedToolchain, ToolKind, ToolSource, ToolSpec,
    };
    use camino::Utf8PathBuf;

    fn toolchain_with_pinned_cxx(path: &str) -> ResolvedToolchain {
        let pinned = |kind, p: &str| ResolvedTool {
            kind,
            path: Utf8PathBuf::from(p),
            spec: ToolSpec::Path(Utf8PathBuf::from(p)),
            source: ToolSource::Cli,
        };
        ResolvedToolchain {
            cxx: Some(pinned(ToolKind::CxxCompiler, path)),
            ar: pinned(ToolKind::Archiver, "/llvm/bin/llvm-lib.exe"),
            cc: None,
        }
    }

    #[test]
    fn explicit_clang_cl_path_takes_the_discovered_overlay() {
        // A pinned `clang-cl` path is never the discovered `cl.exe`, yet
        // still needs the discovered INCLUDE/LIB/PATH because `clang-cl`
        // ships no CRT/SDK headers.  The `ClangCl` early return precedes
        // `path_is_discovered_msvc_cl`, so this holds without a Windows
        // host or a real install.
        let toolchain = toolchain_with_pinned_cxx("/llvm/bin/clang-cl.exe");
        assert!(discovered_msvc_install_applies(
            &toolchain,
            CompilerKind::ClangCl
        ));
    }

    #[test]
    fn explicit_non_clang_cl_path_still_defers_to_install_match() {
        // A pinned `cl.exe` from a *different* toolset detects as
        // `CompilerKind::Msvc`, not `ClangCl`, so it reaches the path
        // comparison, which is false without a matching discovered
        // install: two toolsets' SDKs are never mixed.
        let toolchain = toolchain_with_pinned_cxx("/some/other/vs/cl.exe");
        assert!(!discovered_msvc_install_applies(
            &toolchain,
            CompilerKind::Msvc
        ));
    }

    #[test]
    fn package_segment_anchors_after_the_profile_build_root() {
        // A project checked out under a `packages/` directory: the
        // unanchored search would report `proj` (and mislabel the
        // `Compiling` banner); anchoring past the profile root
        // finds the planner's own segment.
        let path = "/home/u/packages/proj/build/dev/packages/foo/src_main.cc.o";
        assert_eq!(
            package_segment_candidates(path, Some("/home/u/packages/proj/build/dev")),
            (false, [Some("foo"), Some("foo/src_main.cc.o")])
        );
        assert_eq!(
            package_segment_candidates(path, None),
            (false, [Some("proj"), Some("proj/build")])
        );
        // Paths the planner did not route through the per-package
        // tree stay unattributed.
        assert_eq!(
            package_segment_candidates(
                "/home/u/proj/build/dev/stamp",
                Some("/home/u/proj/build/dev")
            ),
            (false, [None, None])
        );
    }

    /// A scoped package's artifacts live two components below
    /// `packages/`; the scoped candidate re-joins them so the caller
    /// can match `<scope>/<name>` against the workspace package set.
    #[test]
    fn package_segment_yields_the_scoped_candidate() {
        let path = "/w/build/dev/packages/fmtlib/fmt/src_lib.cc.o";
        assert_eq!(
            package_segment_candidates(path, Some("/w/build/dev")),
            (false, [Some("fmtlib"), Some("fmtlib/fmt")])
        );
        // An output file directly under `packages/<name>` (a bare
        // package's executable) has no second component.
        assert_eq!(
            package_segment_candidates("/w/build/dev/packages/tool", Some("/w/build/dev")),
            (false, [Some("tool"), None])
        );
    }

    fn plan_of(planned: &[&str]) -> cabin_build::BuildGraph {
        cabin_build::BuildGraph {
            actions: Vec::new(),
            dialect: cabin_build::Dialect::GnuLike,
            default_outputs: Vec::new(),
            target_outputs: std::collections::BTreeMap::new(),
            shared_libraries: std::collections::BTreeMap::new(),
            exports: std::collections::BTreeMap::new(),
            plugins: std::collections::BTreeMap::new(),
            planned_packages: planned.iter().map(|name| (*name).to_owned()).collect(),
            build_context_packages: BTreeSet::new(),
            compile_commands: Vec::new(),
            standard_violations: Vec::new(),
            standard_compat_violations: Vec::new(),
            pch_notes: Vec::new(),
            flag_stamps: std::collections::BTreeMap::new(),
        }
    }

    /// The target context plans the scoped `acme/foo` and the build
    /// context a bare `acme`: each context's path names its own
    /// package, though `acme` is a reading of both.
    #[test]
    fn planned_package_reads_each_context_against_its_own_plan() {
        let mut plan = plan_of(&["acme/foo"]);
        plan.append(plan_of(&["acme"]));
        let root = Some("/w/build/dev");
        assert_eq!(
            planned_package_of(
                "/w/build/dev/packages/acme/foo/obj/foo/src/foo.c.o",
                root,
                &plan
            ),
            Some("acme/foo")
        );
        assert_eq!(
            planned_package_of(
                "/w/build/dev/build-machine/packages/acme/obj/acme/src/main.c.o",
                root,
                &plan
            ),
            Some("acme")
        );
    }
}
