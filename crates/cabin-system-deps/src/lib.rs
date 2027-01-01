//! `pkg-config` runner behind the `pkg-config` lines of build
//! scripts.
//!
//! `cabin-system-deps` is the only crate that knows how to spawn
//! `pkg-config`, parse its output, and translate the result into
//! typed flag contributions for Cabin's build planner.  It mirrors
//! the boundary the other developer-tools crates
//! (`cabin-fmt`, `cabin-tidy`) keep:
//!
//! - the crate owns executable resolution and `pkg-config`
//!   command-line construction;
//! - it accepts typed inputs ([`SystemDependencyProbeRequest`])
//!   and emits typed outcomes ([`SystemDependencyResolution`]);
//! - it never reads Cabin's configuration files, walks the
//!   filesystem, or merges resolved flags into the build planner;
//!   the orchestration layer hands the report to the planner.
//!
//! Cabin spawns `pkg-config` only when a build script that ran
//! reports a `pkg-config` line.

#![deny(missing_docs)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::process::{Command, Output};

use camino::{Utf8Path, Utf8PathBuf};

use miette::Diagnostic;
use thiserror::Error;

use cabin_core::version_req::{Bound, Relation, bounds, parse_lenient};
use cabin_env::CABIN_PKG_CONFIG as CABIN_PKG_CONFIG_ENV;

/// Default executable name Cabin spawns when [`CABIN_PKG_CONFIG_ENV`]
/// is not set.  Resolved against `PATH` by the child process spawn.
const DEFAULT_PKG_CONFIG_EXECUTABLE: &str = "pkg-config";

/// Resolve the `pkg-config` executable Cabin should spawn.
///
/// Reads [`CABIN_PKG_CONFIG_ENV`] via the supplied env-lookup
/// closure: a non-empty value is used verbatim, otherwise the
/// default executable name is returned and the spawn relies on
/// `PATH`.  The closure interface keeps the function pure so
/// tests can pass a fake env without touching the process
/// environment.
pub fn resolve_pkg_config_executable<F>(env: F) -> OsString
where
    F: Fn(&str) -> Option<OsString>,
{
    cabin_env::resolve_tool_executable(env, CABIN_PKG_CONFIG_ENV, DEFAULT_PKG_CONFIG_EXECUTABLE)
}

/// Typed `pkg-config` tool handle.
///
/// Holds the resolved executable name (or absolute path) and the
/// optional extra env vars Cabin applies to every child
/// invocation.  Constructed once per orchestrating call and
/// reused across every module.
#[derive(Debug, Clone)]
pub struct PkgConfigTool {
    executable: OsString,
    extra_env: BTreeMap<OsString, OsString>,
}

impl PkgConfigTool {
    /// Build a [`PkgConfigTool`] from a resolved executable.
    pub fn new(executable: OsString) -> Self {
        Self {
            executable,
            extra_env: BTreeMap::new(),
        }
    }

    /// Build a [`PkgConfigTool`] by reading
    /// [`CABIN_PKG_CONFIG_ENV`] from the supplied env closure.
    /// Convenience for callers that do not already have a
    /// resolved [`OsString`] handy.
    pub fn from_env<F>(env: F) -> Self
    where
        F: Fn(&str) -> Option<OsString>,
    {
        Self::new(resolve_pkg_config_executable(env))
    }

    /// Set an additional environment variable that is applied to
    /// every spawned `pkg-config` invocation.  Used by tests that
    /// need to point the fake binary at a fixture directory
    /// without mutating the process environment.
    #[must_use]
    pub fn with_extra_env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.extra_env.insert(key.into(), value.into());
        self
    }

    /// Verify the executable can be spawned by running
    /// `pkg-config --version`.  Any exit status counts as available.
    ///
    /// # Errors
    /// Returns [`PkgConfigError::ExecutableNotFound`] when spawning
    /// `pkg-config --version` fails with `NotFound`, and
    /// [`PkgConfigError::InvocationFailed`] for any other spawn error.
    pub fn check_available(&self) -> Result<(), PkgConfigError> {
        run_pkg_config(self, "--version", [OsString::from("--version")]).map(|_| ())
    }

    fn apply_extra_env(&self, cmd: &mut Command) {
        for (k, v) in &self.extra_env {
            cmd.env(k, v);
        }
    }
}

/// Inputs for [`probe_system_dependency`].
///
/// The orchestration layer fills this in from already-resolved
/// typed values: each module a build script named plus
/// the shared [`PkgConfigTool`] handle.
#[derive(Debug, Clone)]
pub struct SystemDependencyProbeRequest<'a> {
    /// The module name passed to `pkg-config`.
    pub name: &'a str,
    /// Free-form version requirement string as the build script
    /// wrote it.  Empty when no version constraint was specified.
    pub version_requirement: &'a str,
    /// The shared `pkg-config` handle.
    pub tool: &'a PkgConfigTool,
}

/// Successful probe details for a single module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemDependencyResolution {
    /// The module name.
    pub name: String,
    /// Typed contributions from `pkg-config --cflags` and
    /// `pkg-config --libs`, classified by purpose.
    pub flags: SystemDependencyFlags,
}

/// Typed flag contributions derived from a successful
/// `pkg-config` probe.  The orchestration layer hands these to the
/// build planner for the library a build script supplies.
///
/// All vectors preserve the order `pkg-config` reported because
/// link ordering and include-path ordering are load-bearing for
/// C/C++ builds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemDependencyFlags {
    /// Include directories from `-I` tokens in `--cflags` that must
    /// stay plain `-I` search paths: the compiler's default search
    /// dirs (`/usr/include`, `/usr/local/include`), which must not be
    /// re-spelled `-isystem`.  The `-I` prefix has been stripped.
    pub include_dirs: Vec<Utf8PathBuf>,
    /// Every other include directory extracted from `-I` tokens in
    /// `--cflags`.  System libraries are third-party code, so the
    /// build marks these as system search paths (`-isystem`),
    /// keeping diagnostics inside the library's headers quiet.
    pub system_include_dirs: Vec<Utf8PathBuf>,
    /// Remaining compile arguments from `--cflags` after include
    /// directories were classified out.  Preserved verbatim in
    /// the order `pkg-config` emitted them.
    pub extra_compile_args: Vec<String>,
    /// Every token reported by `--libs`, in order.  The link
    /// driver appends these verbatim to the link command.
    pub ldflags: Vec<String>,
}

/// Compiler default search directories that must not be re-spelled
/// as `-isystem`: GCC documents that `-isystem` changes the order of
/// the system include chain, which `#include_next` depends on, and
/// naming `/usr/include` that way moves it ahead of libstdc++'s
/// headers, so `<cstdlib>`'s `#include_next <stdlib.h>` fails.
/// `pkg-config` normally omits its built-in default dirs from
/// `--cflags`; when a `.pc` file forces one through anyway, it stays
/// in the plain `-I` bucket - which the compiler then ignores for
/// directories it already searches.
const DEFAULT_SEARCH_INCLUDE_DIRS: &[&str] = &["/usr/include", "/usr/local/include"];

/// Errors surfaced by the probe layer.
///
/// Every variant carries a stable `cabin::system_deps::<symbol>`
/// diagnostic code so external tooling can match against it.
#[derive(Debug, Error, Diagnostic)]
pub enum PkgConfigError {
    /// The `pkg-config` executable Cabin tried to spawn was not
    /// found on the host.
    #[error("pkg-config executable {executable:?} was not found on PATH")]
    #[diagnostic(
        code(cabin::system_deps::executable_not_found),
        help(
            "install `pkg-config` (e.g. via your OS package manager) and re-run, or set `{}` to an absolute path",
            CABIN_PKG_CONFIG_ENV
        )
    )]
    ExecutableNotFound {
        /// Executable Cabin tried to spawn.
        executable: String,
    },

    /// `pkg-config` could not be invoked for a reason other than
    /// "not found" (permission denied, I/O error, etc.).
    #[error("failed to invoke pkg-config ({stage}): {detail}")]
    #[diagnostic(code(cabin::system_deps::invocation_failed))]
    InvocationFailed {
        /// Executable Cabin tried to spawn.
        executable: String,
        /// Which probe stage was running when the error happened.
        /// Stable strings: `--version`, `--exists`, `--modversion`,
        /// `--cflags`, `--libs`.
        stage: String,
        /// Stringified underlying error.
        detail: String,
    },

    /// `pkg-config --exists` reported the module was missing.
    #[error("pkg-config module {name:?} was not found")]
    #[diagnostic(
        code(cabin::system_deps::package_not_found),
        help("install the system library or update PKG_CONFIG_PATH so pkg-config can find it")
    )]
    PackageNotFound {
        /// The module name.
        name: String,
        /// Stderr text `pkg-config` produced, trimmed of trailing
        /// whitespace.  Empty when `pkg-config` printed nothing.
        stderr: String,
    },

    /// The module was found but its installed version did not
    /// satisfy the requirement.
    #[error(
        "pkg-config module {name:?} does not satisfy version requirement {requirement:?}{}",
        display_installed(installed.as_deref())
    )]
    #[diagnostic(
        code(cabin::system_deps::version_mismatch),
        help(
            "install a version that satisfies the requirement, which the build script of the package that uses the library sets"
        )
    )]
    VersionMismatch {
        /// The module name.
        name: String,
        /// The requirement as the build script wrote it.
        requirement: String,
        /// Installed version `pkg-config` reported, or `None`
        /// when `pkg-config` declined to report a version.
        installed: Option<String>,
    },

    /// The version requirement string is neither a
    /// recognized `SemVer` comparator list nor a sequence of
    /// `op version` pairs with a `pkg-config` comparison operator.
    /// Detected before `pkg-config` runs.  The probe layer never
    /// rewrites the user's text; the diagnostic quotes it
    /// verbatim.
    #[error("pkg-config module {name:?} has unsupported version requirement {requirement:?}")]
    #[diagnostic(code(cabin::system_deps::invalid_version_requirement))]
    InvalidVersionRequirement {
        /// The module name.
        name: String,
        /// Free-form requirement string Cabin failed to interpret.
        requirement: String,
    },

    /// `pkg-config` exited non-zero for a reason other than
    /// "package missing" or "version mismatch".  Typical causes
    /// include malformed `.pc` files or environment-variable
    /// misconfiguration.
    #[error(
        "pkg-config failed while probing module {name:?}{}",
        display_block(stderr)
    )]
    #[diagnostic(code(cabin::system_deps::pkg_config_failed))]
    PkgConfigFailed {
        /// The module name.
        name: String,
        /// Stage that failed (`--cflags` / `--libs` / `--modversion`).
        stage: String,
        /// Stderr text `pkg-config` produced.
        stderr: String,
    },

    /// `pkg-config` produced output that the splitter could not
    /// turn back into a sequence of argv-shaped tokens.  Surfaced
    /// rather than silently dropped because compile / link
    /// behavior depends on every token.
    #[error("pkg-config produced unparsable output for module {name:?}: {detail}")]
    #[diagnostic(code(cabin::system_deps::malformed_output))]
    MalformedOutput {
        /// The module name.
        name: String,
        /// Short human-readable detail.
        detail: String,
        /// Raw output `pkg-config` emitted.
        raw: String,
    },
}

fn display_installed(installed: Option<&str>) -> String {
    match installed {
        Some(v) => format!(" (installed: {v})"),
        None => String::new(),
    }
}

fn display_block(stderr: &str) -> String {
    if stderr.is_empty() {
        String::new()
    } else {
        format!(": {stderr}")
    }
}

/// Probe a single module through `pkg-config`.
///
/// The implementation always asks `pkg-config` to evaluate the
/// version constraint when one is present so the comparison
/// honors pkg-config's own RPM-style version rules.  Cabin
/// converts the comparator list to `pkg-config`'s argv form
/// where possible; a requirement that is not recognizable
/// `SemVer` is forwarded as its whitespace-separated `op version`
/// pairs, each preceded by the module name.
///
/// # Errors
/// Returns [`PkgConfigError::InvalidVersionRequirement`] when the
/// version requirement is neither recognizable `SemVer` nor a
/// sequence of `op version` pairs.  When `--exists` fails, returns
/// [`PkgConfigError::PackageNotFound`] or
/// [`PkgConfigError::VersionMismatch`] via `classify_exists_failure`.
/// Returns [`PkgConfigError::PkgConfigFailed`] when `--cflags` or
/// `--libs` exit non-zero, and [`PkgConfigError::MalformedOutput`]
/// when their output cannot be split into argv tokens (including a
/// trailing `-I` with no path).  Propagates
/// [`PkgConfigError::ExecutableNotFound`] or
/// [`PkgConfigError::InvocationFailed`] when a `pkg-config` spawn
/// fails (with `NotFound` or any other error, respectively).
#[tracing::instrument(level = "debug", skip_all)]
pub fn probe_system_dependency(
    req: &SystemDependencyProbeRequest<'_>,
) -> Result<SystemDependencyResolution, PkgConfigError> {
    let constraints = build_constraints(req.name, req.version_requirement)?;

    // Stage 1: existence + version check. `--print-errors`
    // causes pkg-config to emit a human-readable description on
    // stderr that we can surface to the user.
    let exists_output = run_pkg_config(
        req.tool,
        "--exists",
        [OsString::from("--print-errors"), OsString::from("--exists")]
            .into_iter()
            .chain(constraints.iter().cloned()),
    )?;
    if !exists_output.status.success() {
        let stderr = trim_output(&exists_output.stderr);
        return Err(classify_exists_failure(
            req.name,
            req.version_requirement,
            // A constraint is there exactly when tokens follow the
            // leading module name.
            constraints.len() > 1,
            stderr,
            req.tool,
        )?);
    }

    // Stage 2 / 3: --cflags and --libs.  The version constraint
    // was already enforced by --exists, so we ask pkg-config
    // for the bare module's flags.  The real pkg-config's
    // --cflags / --libs deduplicate by module name when the
    // constraints all refer to the same module; passing the
    // bare name keeps the response unambiguous across
    // implementations.
    let cflags_text = query(req.tool, "--cflags", req.name)?;
    let libs_text = query(req.tool, "--libs", req.name)?;
    let malformed = |detail: &str, raw: &str| PkgConfigError::MalformedOutput {
        name: req.name.to_owned(),
        detail: detail.to_owned(),
        raw: raw.to_owned(),
    };
    let cflag_tokens =
        split_pkg_config_output(&cflags_text).map_err(|detail| malformed(detail, &cflags_text))?;
    let lib_tokens =
        split_pkg_config_output(&libs_text).map_err(|detail| malformed(detail, &libs_text))?;

    let mut flags =
        classify_cflag_tokens(cflag_tokens).map_err(|detail| malformed(detail, &cflags_text))?;
    flags.ldflags = lib_tokens;

    Ok(SystemDependencyResolution {
        name: req.name.to_owned(),
        flags,
    })
}

/// Whether `dir` is `/usr/include` by another path, such as
/// `/usr/lib/pkgconfig/../../include` or a symlink.  A relative path does
/// not count: the compiler resolves it from another directory.
///
/// Outside Verus: the file system answers.  Assumed is that all paths of
/// one directory have one real path.
/// `classify_knows_usr_include_by_another_path` covers it.
fn is_usr_include(dir: &Utf8Path) -> bool {
    let usr_include = Utf8Path::new("/usr/include");
    dir.is_absolute()
        && matches!(
            (dir.canonicalize_utf8(), usr_include.canonicalize_utf8()),
            (Ok(dir), Ok(usr_include)) if dir == usr_include
        )
}

/// Classify `--cflags` tokens into the typed flag buckets: `-I`
/// directories split into the plain and system include lists (see
/// [`SystemDependencyFlags`]), everything else passed through as
/// compile args.  Include dirs dedupe as paths across both buckets
/// while preserving first-seen order.  `Err(detail)` reports a
/// malformed shape (a trailing `-I` with no path) for the caller to
/// wrap into [`PkgConfigError::MalformedOutput`].
///
/// Outside Verus: [`Utf8PathBuf`]'s equality has no specification.
/// Assumed is that it compares components, so that repeated and trailing
/// slashes make no difference.
/// `classify_knows_a_default_search_dir_with_extra_slashes` covers it, and
/// `classify_keeps_default_search_dirs_in_plain_include_bucket` that other
/// directories stay apart.
fn classify_cflag_tokens(tokens: Vec<String>) -> Result<SystemDependencyFlags, &'static str> {
    let mut flags = SystemDependencyFlags::default();
    let mut seen_include_dirs: BTreeSet<Utf8PathBuf> = BTreeSet::new();
    let mut iter = tokens.into_iter().peekable();
    while let Some(tok) = iter.next() {
        if let Some(rest) = tok.strip_prefix("-I") {
            let path_str = if rest.is_empty() {
                match iter.next() {
                    Some(next) => next,
                    None => return Err("trailing `-I` with no path"),
                }
            } else {
                rest.to_owned()
            };
            let path = Utf8PathBuf::from(path_str);
            if seen_include_dirs.insert(path.clone()) {
                // As paths: pkg-config drops `-I/usr/include`, not `-I/usr/include/`.
                if DEFAULT_SEARCH_INCLUDE_DIRS.iter().any(|dir| path == *dir)
                    || is_usr_include(&path)
                {
                    flags.include_dirs.push(path);
                } else {
                    flags.system_include_dirs.push(path);
                }
            }
            continue;
        }
        flags.extra_compile_args.push(tok);
    }
    Ok(flags)
}

/// The pkg-config argv for a Cabin version requirement: the module
/// name, then one `name op version` triple for each constraint.
fn build_constraints(name: &str, requirement: &str) -> Result<Vec<OsString>, PkgConfigError> {
    let raw = requirement.trim();
    let mut argv: Vec<OsString> = Vec::new();
    argv.push(OsString::from(name));
    if !raw.is_empty() {
        if let Some(constraints) = convert_requirement(raw) {
            for (op, ver) in constraints {
                argv.push(OsString::from(name));
                argv.push(OsString::from(op));
                argv.push(OsString::from(ver));
            }
        } else {
            let invalid = || PkgConfigError::InvalidVersionRequirement {
                name: name.to_owned(),
                requirement: requirement.to_owned(),
            };
            // `raw` is non-empty after trimming, so `split` always
            // carries at least one token and a successful parse
            // below pushes at least one `name op version` triple.
            let split: Vec<&str> = raw.split_whitespace().collect();
            // We require alternating `op version` pairs.  A single
            // token can never carry both (glued forms like `>=1.2`
            // parse as SemVer above), and pkg-config's positional
            // grammar repeats the module name before every constraint
            // (`name >= 1.0 name < 2.0`) - gluing the pairs after a
            // single name would make pkg-config read a stray `<` as
            // another module name.  Anything that does not fit the
            // pair shape gets a typed error instead of a garbage argv.
            if !split.len().is_multiple_of(2) {
                return Err(invalid());
            }
            for pair in split.chunks(2) {
                // pkgconf parses options after positionals and splits an
                // operand at a comma, so an untrusted `--log-file=x` would
                // run as an option and `0,/tmp/x.pc` would name a second
                // module, by a file's path.  A version starts with an
                // alphanumeric and is written in these characters.
                let version = |operand: &str| {
                    operand.starts_with(|c: char| c.is_ascii_alphanumeric())
                        && operand.bytes().all(|b| {
                            b.is_ascii_alphanumeric()
                                || matches!(b, b'.' | b'_' | b'+' | b'-' | b'~')
                        })
                };
                if !matches!(pair[0], "=" | "!=" | "<" | "<=" | ">" | ">=") || !version(pair[1]) {
                    return Err(invalid());
                }
                argv.push(OsString::from(name));
                argv.push(OsString::from(pair[0]));
                argv.push(OsString::from(pair[1]));
            }
        }
    }
    Ok(argv)
}

/// Convert a Cabin / npm-flavored `SemVer` requirement into a
/// list of `(operator, version)` pairs the pkg-config CLI
/// accepts.  Returns `None` when the input cannot be parsed as
/// `SemVer` so the caller can fall back to forwarding its
/// `op version` pairs as written.
fn convert_requirement(raw: &str) -> Option<Vec<(String, String)>> {
    let req = parse_lenient(raw).ok()?;
    let mut out: Vec<(String, String)> = Vec::new();
    for comp in &req.comparators {
        for (op, version) in comparator_to_pkg_config(comp) {
            out.push((op.to_owned(), version));
        }
    }
    // `*` parses as `VersionReq` with no comparators; the call site
    // treats `Some(empty)` as "no pkg-config version constraint"
    // (nothing follows the module name) and the wildcard does not flow
    // into the `op version` fallback path that would reject `*` as
    // unparsable.
    Some(out)
}

/// What [`bounds`] gives for `comp`, in pkg-config's operators and text.
/// The bounds are proven for releases by number.  pkg-config compares text,
/// segment by segment.  That it agrees where the requirement names no
/// pre-release is for `pkg_config_accepts_the_releases_that_a_requirement_does`,
/// which also names the exception.  pkg-config has no `SemVer` pre-release
/// ordering, so a pre-release is kept as written.
fn comparator_to_pkg_config(comp: &semver::Comparator) -> Vec<(&'static str, String)> {
    let Some((low, high)) = bounds(comp) else {
        // Above the last major.  The bound is only text, so the one after
        // it is still spelled exactly.
        return vec![(">=", (u128::from(comp.major) + 1).to_string())];
    };
    let constraint = |bound: Bound| {
        let (major, minor, patch) = bound.version;
        let named = (major, Some(minor), Some(patch)) == (comp.major, comp.minor, comp.patch);
        let mut written = format!("{major}.{minor}.{patch}");
        let mut shortest = series_start(major, minor, patch);
        if named && !comp.pre.is_empty() {
            written = format!("{written}-{}", comp.pre);
            shortest.clone_from(&written);
        }
        match bound.relation {
            Relation::Equal => ("=", written),
            Relation::Above => (">", written),
            Relation::AtLeast => (">=", shortest),
            Relation::Below => ("<", shortest),
            Relation::AtMost => ("<=", written),
        }
    };
    low.into_iter().chain(high).map(constraint).collect()
}

/// The version a series starts at, spelled with its trailing zero
/// segments dropped.  pkg-config sorts `2` below `2.0` below `2.0.0`, so
/// only the shortest spelling is at or below every version of the
/// series, however many segments the installed module reports: `< 2`
/// rejects `2`, `2.0`, and `2.0.0`, where `< 2.0.0` accepts `2.0`.
fn series_start(major: u64, minor: u64, patch: u64) -> String {
    match (minor, patch) {
        (0, 0) => major.to_string(),
        (_, 0) => format!("{major}.{minor}"),
        _ => format!("{major}.{minor}.{patch}"),
    }
}

/// Split `pkg-config` output into argv tokens using POSIX shell
/// word rules: whitespace separation, single quotes, double
/// quotes, and backslash escapes ([`cabin_env::split_flag_text`],
/// whose pre-pass keeps `#` literal and treats `\r` as a
/// separator - flag text is not a shell command line).  `Err`
/// reports malformed input - an unterminated quote or a trailing
/// backslash - for the caller to wrap into
/// [`PkgConfigError::MalformedOutput`].
fn split_pkg_config_output(input: &str) -> Result<Vec<String>, &'static str> {
    cabin_env::split_flag_text(input).ok_or("unbalanced quotes or trailing backslash")
}

fn run_pkg_config<I>(tool: &PkgConfigTool, stage: &str, args: I) -> Result<Output, PkgConfigError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut cmd = Command::new(&tool.executable);
    // The registry credentials are Cabin's input, not
    // pkg-config's: scrub them so the spawned tool can never
    // read them.
    cabin_env::without_registry_credentials(&mut cmd);
    cmd.args(args);
    tool.apply_extra_env(&mut cmd);
    cmd.output().map_err(|err| {
        let executable = tool.executable.to_string_lossy().into_owned();
        if err.kind() == std::io::ErrorKind::NotFound {
            PkgConfigError::ExecutableNotFound { executable }
        } else {
            PkgConfigError::InvocationFailed {
                executable,
                stage: stage.to_owned(),
                detail: err.to_string(),
            }
        }
    })
}

/// The trimmed stdout of `pkg-config <stage> <name>`, which must succeed.
fn query(tool: &PkgConfigTool, stage: &str, name: &str) -> Result<String, PkgConfigError> {
    let output = run_pkg_config(tool, stage, [stage, name].map(OsString::from))?;
    if !output.status.success() {
        return Err(PkgConfigError::PkgConfigFailed {
            name: name.to_owned(),
            stage: stage.to_owned(),
            stderr: trim_output(&output.stderr),
        });
    }
    Ok(trim_output(&output.stdout))
}

fn classify_exists_failure(
    name: &str,
    requirement: &str,
    had_constraint: bool,
    stderr: String,
    tool: &PkgConfigTool,
) -> Result<PkgConfigError, PkgConfigError> {
    // Disambiguate "package not found" from "version mismatch".
    // If we attached a constraint, re-run --exists without it;
    // if that succeeds, the failure is a version mismatch.
    if had_constraint {
        let bare = run_pkg_config(tool, "--exists", ["--exists", name].map(OsString::from))?;
        if bare.status.success() {
            let installed = best_effort_modversion(tool, name);
            return Ok(PkgConfigError::VersionMismatch {
                name: name.to_owned(),
                requirement: requirement.to_owned(),
                installed,
            });
        }
    }
    Ok(PkgConfigError::PackageNotFound {
        name: name.to_owned(),
        stderr,
    })
}

fn trim_output(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim_end().to_owned()
}

/// Best-effort `--modversion` fetch: returns the reported version,
/// or `None` when the spawn fails or `pkg-config` exits non-zero.
/// Callers treat a missing version as non-fatal.  Pass only the
/// bare module name so the response is a single version string,
/// never a list.
fn best_effort_modversion(tool: &PkgConfigTool, name: &str) -> Option<String> {
    match run_pkg_config(
        tool,
        "--modversion",
        ["--modversion", name].map(OsString::from),
    ) {
        Ok(out) if out.status.success() => Some(trim_output(&out.stdout)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8PathBuf;
    use std::assert_matches;

    fn env_returning<'a>(
        pairs: &'a [(&'a str, &'a str)],
    ) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| OsString::from(*v))
        }
    }

    #[test]
    fn default_executable_is_pkg_config_when_env_unset() {
        let resolved = resolve_pkg_config_executable(|_| None);
        assert_eq!(resolved, "pkg-config");
    }

    #[cfg(unix)]
    #[test]
    fn an_override_that_is_not_utf8_stays_as_it_is() {
        use std::os::unix::{ffi::OsStringExt, fs::symlink};
        let dir = assert_fs::TempDir::new().unwrap();
        let name = OsString::from_vec(b"pkg-config-\xff".to_vec());
        let path = dir.path().join(name).into_os_string();
        let env = |name: &str| (name == CABIN_PKG_CONFIG_ENV).then(|| path.clone());
        assert_eq!(resolve_pkg_config_executable(env), path);
        let tool = PkgConfigTool::from_env(env);
        assert_eq!(tool.executable, path);
        // Some file systems refuse the name, or to follow a link.
        let _ = symlink(std::env::current_exe().unwrap(), &path);
        let mut started = assert_cmd::Command::new(&path);
        if started.arg("--version").output().is_ok() {
            tool.check_available().unwrap();
        }
    }

    /// The program of these tests refuses the option, but it starts.
    #[test]
    fn a_tool_is_available_whatever_its_exit_status() {
        let program = std::env::current_exe().unwrap();
        let mut refused = assert_cmd::Command::new(&program);
        refused.arg("--version").assert().failure();
        PkgConfigTool::new(program.into())
            .check_available()
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_tool_that_cannot_start_is_named_with_its_stage_and_the_reason() {
        let file = assert_fs::NamedTempFile::new("pkg-config").unwrap();
        std::fs::write(file.path(), "").unwrap();
        let started = assert_cmd::Command::new(file.path()).output();
        let reason = started.unwrap_err().to_string();
        let tool = PkgConfigTool::new(file.path().into());
        let probe = probe_system_dependency(&SystemDependencyProbeRequest {
            name: "zlib",
            version_requirement: "",
            tool: &tool,
        });
        for (error, failed) in [
            (tool.check_available().unwrap_err(), "--version"),
            (probe.unwrap_err(), "--exists"),
        ] {
            let PkgConfigError::InvocationFailed {
                executable,
                stage,
                detail,
            } = error
            else {
                panic!("{error:?}");
            };
            assert_eq!(executable, file.path().to_string_lossy());
            assert_eq!((&*stage, &detail), (failed, &reason));
        }
    }

    #[test]
    fn text_of_a_tool_loses_only_the_space_at_its_end() {
        assert_eq!(trim_output(b"  a b \t\r\n\n"), "  a b");
        let odd = trim_output(b"  a \xff b\n");
        assert!(odd.starts_with("  a ") && odd.ends_with(" b"), "{odd}");
    }

    #[test]
    fn a_message_has_what_pkg_config_told() {
        let mismatch = PkgConfigError::VersionMismatch {
            name: "fmt".to_owned(),
            requirement: ">=9".to_owned(),
            installed: Some("8.1.1".to_owned()),
        };
        let failed = PkgConfigError::PkgConfigFailed {
            name: "fmt".to_owned(),
            stage: "--libs".to_owned(),
            stderr: "bad file".to_owned(),
        };
        for (error, parts) in [
            (mismatch, &["fmt", ">=9", "8.1.1"][..]),
            (failed, &["fmt", "bad file"]),
        ] {
            let message = error.to_string();
            assert!(parts.iter().all(|part| message.contains(part)), "{message}");
        }
    }

    #[test]
    fn env_override_wins_when_non_empty() {
        let env = env_returning(&[(CABIN_PKG_CONFIG_ENV, "/opt/pkgconf/bin/pkg-config")]);
        let resolved = resolve_pkg_config_executable(env);
        assert_eq!(resolved, OsString::from("/opt/pkgconf/bin/pkg-config"));
    }

    #[test]
    fn empty_env_value_falls_back_to_default() {
        let env = env_returning(&[(CABIN_PKG_CONFIG_ENV, "")]);
        let resolved = resolve_pkg_config_executable(env);
        assert_eq!(resolved, OsString::from(DEFAULT_PKG_CONFIG_EXECUTABLE));
    }

    #[test]
    fn split_returns_empty_for_empty_input() {
        let tokens = split_pkg_config_output("").unwrap();
        assert!(tokens.is_empty());
    }

    #[test]
    fn split_handles_simple_whitespace_separated_tokens() {
        let tokens = split_pkg_config_output("-I/usr/include  -D_FOO=bar -lssl").unwrap();
        assert_eq!(tokens, vec!["-I/usr/include", "-D_FOO=bar", "-lssl"]);
    }

    #[test]
    fn split_collapses_repeated_whitespace_and_trims() {
        let tokens = split_pkg_config_output("\n\t -L/opt\t-lcrypto\n").unwrap();
        assert_eq!(tokens, vec!["-L/opt", "-lcrypto"]);
    }

    #[test]
    fn split_unwraps_single_quoted_tokens() {
        let tokens = split_pkg_config_output("'-I/path with space' -lfoo").unwrap();
        assert_eq!(tokens, vec!["-I/path with space", "-lfoo"]);
    }

    #[test]
    fn split_unwraps_double_quoted_tokens_with_escapes() {
        let tokens = split_pkg_config_output("\"-Dgreet=\\\"hi\\\"\" -lbar").unwrap();
        assert_eq!(tokens, vec!["-Dgreet=\"hi\"", "-lbar"]);
    }

    #[test]
    fn split_supports_backslash_escapes_outside_quotes() {
        let tokens = split_pkg_config_output("-I/path\\ with\\ space -lfoo").unwrap();
        assert_eq!(tokens, vec!["-I/path with space", "-lfoo"]);
    }

    #[test]
    fn split_rejects_unterminated_quotes() {
        split_pkg_config_output("'unterminated").unwrap_err();
    }

    #[test]
    fn split_keeps_hash_tokens_literal() {
        // A `.pc` value can carry a `#` mid-line; it must stay a
        // literal token, never start a comment that silently drops
        // the flags after it.
        let tokens = split_pkg_config_output("-L/opt/lib #legacy -lfoo").unwrap();
        assert_eq!(tokens, vec!["-L/opt/lib", "#legacy", "-lfoo"]);
    }

    #[test]
    fn split_treats_carriage_return_as_separator() {
        // CRLF-contaminated multi-line output must not glue a `\r`
        // onto a token.
        let tokens = split_pkg_config_output("-Ifoo\r\n-Ibar").unwrap();
        assert_eq!(tokens, vec!["-Ifoo", "-Ibar"]);
    }

    #[test]
    fn split_rejects_trailing_backslash() {
        split_pkg_config_output("-lfoo \\").unwrap_err();
    }

    #[test]
    fn split_yields_empty_quoted_token() {
        let tokens = split_pkg_config_output("-DEMPTY= ''").unwrap();
        assert_eq!(tokens, vec!["-DEMPTY=", ""]);
    }

    #[test]
    fn convert_caret_to_pkg_config_pair() {
        let pairs = convert_requirement("^1.2").unwrap();
        assert_eq!(
            pairs,
            vec![
                (">=".to_owned(), "1.2".to_owned()),
                ("<".to_owned(), "2".to_owned()),
            ]
        );
    }

    #[test]
    fn convert_zero_caret_uses_minor_bump() {
        let pairs = convert_requirement("^0.2").unwrap();
        assert_eq!(
            pairs,
            vec![
                (">=".to_owned(), "0.2".to_owned()),
                ("<".to_owned(), "0.3".to_owned()),
            ]
        );
    }

    #[test]
    fn convert_tilde_uses_minor_bump() {
        let pairs = convert_requirement("~1.2.3").unwrap();
        assert_eq!(
            pairs,
            vec![
                (">=".to_owned(), "1.2.3".to_owned()),
                ("<".to_owned(), "1.3".to_owned()),
            ]
        );
    }

    #[test]
    fn convert_simple_inequality_passes_through() {
        let pairs = convert_requirement(">=1.2").unwrap();
        assert_eq!(pairs, vec![(">=".to_owned(), "1.2".to_owned())]);
    }

    #[test]
    fn convert_exact_emits_pkg_config_equals() {
        let pairs = convert_requirement("=1.0.0").unwrap();
        assert_eq!(pairs, vec![("=".to_owned(), "1.0.0".to_owned())]);
    }

    /// pkg-config sorts `1.2` below `1.2.0`, so a bound written with
    /// trailing zeros would put a module reporting `1.2` on the wrong side.
    #[test]
    fn convert_lower_bounds_admit_every_spelling_of_the_version() {
        let pairs = |raw: &str| {
            convert_requirement(raw)
                .unwrap()
                .into_iter()
                .map(|(op, v)| format!("{op} {v}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(pairs(">=1.2.0"), [">= 1.2"]);
        assert_eq!(pairs("<1.2.0"), ["< 1.2"]);
        assert_eq!(pairs("^0.0"), [">= 0", "< 0.1"]);
        assert_eq!(pairs("^0.0.0"), [">= 0", "< 0.0.1"]);
        assert_eq!(pairs("~1.0.0"), [">= 1", "< 1.1"]);
        assert_eq!(pairs(">=1.2.0-rc1"), [">= 1.2.0-rc1"]);
        assert_eq!(pairs("<1.2.0-rc1"), ["< 1.2.0-rc1"]);
        assert_eq!(pairs("^1.2.0-rc1"), [">= 1.2.0-rc1", "< 2"]);
    }

    /// What the installed pkg-config answers, or `None` without one.
    #[cfg(unix)]
    fn installed_pkg_config(command: &mut assert_cmd::Command) -> Option<std::process::Output> {
        match command.output() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("skipping: pkg-config is not on PATH");
                None
            }
            output => Some(output.unwrap()),
        }
    }

    /// `program` without the settings of the user.
    #[cfg(unix)]
    fn without_settings(program: impl AsRef<std::ffi::OsStr>) -> assert_cmd::Command {
        let mut command = assert_cmd::Command::new(program);
        command.env_clear();
        // A program may need the libraries that these point it to, and one
        // built to measure coverage writes where the last one says.
        for name in [
            "PATH",
            "LD_LIBRARY_PATH",
            "DYLD_LIBRARY_PATH",
            "DYLD_FALLBACK_LIBRARY_PATH",
            "LLVM_PROFILE_FILE",
        ] {
            if let Some(dirs) = std::env::var_os(name) {
                command.env(name, dirs);
            }
        }
        command
    }

    /// A directory for the modules of a test, or `None` where a search path
    /// cannot name it.
    #[cfg(unix)]
    fn module_dir() -> Option<assert_fs::TempDir> {
        let dir = assert_fs::TempDir::new().unwrap();
        if std::env::join_paths([dir.path()]).is_err() {
            eprintln!("skipping: the temporary directory has a `:` in its path");
            return None;
        }
        Some(dir)
    }

    #[cfg(unix)]
    #[test]
    fn pkg_config_accepts_the_releases_that_a_requirement_does() {
        let Some(dir) = module_dir() else {
            return;
        };
        // Without an exact version that ends in zero: `=1.2.0` refuses an
        // installed `1.2`, as docs/system-dependencies.md says.
        for requirement in [
            "=1.2", "=1.2.3", ">1.2", ">1.2.0", ">1.2.3", ">=1.2.0", "<1.2.0", "<=1.2", "<=1.2.0",
            "<=1.2.3", "~1", "~1.2.3", "^0", "^0.0", "^0.0.0", "^0.1.0", "^1.2.0", ">1, <10", "*",
        ] {
            let allowed = parse_lenient(requirement).unwrap();
            let argv = build_constraints("installed", requirement).unwrap();
            for (version, release) in [
                ("0", "0.0.0"),
                ("0.0.0", "0.0.0"),
                ("0.0.1", "0.0.1"),
                ("0.1", "0.1.0"),
                ("1", "1.0.0"),
                ("1.2", "1.2.0"),
                ("1.2.0", "1.2.0"),
                ("1.2.3", "1.2.3"),
                ("1.2.10", "1.2.10"),
                ("1.3", "1.3.0"),
                ("2", "2.0.0"),
                ("2.0.0", "2.0.0"),
                ("10.1", "10.1.0"),
            ] {
                let module = format!("Name: x\nDescription: x\nVersion: {version}\n");
                std::fs::write(dir.path().join("installed.pc"), module).unwrap();
                let mut ask = without_settings("pkg-config");
                ask.arg("--exists").args(&argv);
                ask.env("PKG_CONFIG_LIBDIR", dir.path());
                let Some(answer) = installed_pkg_config(&mut ask) else {
                    return;
                };
                assert_eq!(
                    answer.status.success(),
                    allowed.matches(&release.parse().unwrap()),
                    "installed {version}, required {requirement}"
                );
            }
        }
    }

    /// Runs itself again with an environment that says where the modules are.
    #[cfg(unix)]
    #[test]
    fn an_installed_pkg_config_is_asked_as_the_user_set_it_up() {
        const AGAIN: &str = "PKG_CONFIG_TEST_RUNS_AGAIN";
        if std::env::var_os(AGAIN).is_none() {
            let Some(dir) = module_dir() else {
                return;
            };
            for (place, name, version) in [
                ("path", "installed", "1.2"),
                ("libdir", "installed", "1.1"),
                ("libdir", "another", "1.2"),
            ] {
                let module = format!(
                    "prefix=/opt/{place}\nName: x\nDescription: x\nVersion: {version}\n\
                     Cflags: -I${{prefix}}/include\nLibs: -lfrom-{place}\n"
                );
                let place = dir.path().join(place);
                std::fs::create_dir_all(&place).unwrap();
                std::fs::write(place.join(format!("{name}.pc")), module).unwrap();
            }
            let test = "tests::an_installed_pkg_config_is_asked_as_the_user_set_it_up";
            without_settings(std::env::current_exe().unwrap())
                .args(["--exact", test])
                .env(AGAIN, "1")
                .env("PKG_CONFIG_PATH", dir.path().join("path"))
                .env("PKG_CONFIG_LIBDIR", dir.path().join("libdir"))
                .env("PKG_CONFIG_SYSROOT_DIR", "/sysroot")
                .assert()
                .success()
                .stdout(predicates::str::contains("1 passed"));
            return;
        }
        let mut ask = assert_cmd::Command::new("pkg-config");
        if installed_pkg_config(ask.arg("--version")).is_none() {
            return;
        }
        let tool = PkgConfigTool::from_env(|_| None);
        let probe = |name, version_requirement| {
            probe_system_dependency(&SystemDependencyProbeRequest {
                name,
                version_requirement,
                tool: &tool,
            })
        };
        for (name, place) in [("installed", "path"), ("another", "libdir")] {
            let include = format!("/sysroot/opt/{place}/include");
            let flags = probe(name, ">=1.2.0").unwrap().flags;
            assert_eq!(flags.system_include_dirs, [include.as_str()]);
            assert_eq!(flags.ldflags, [format!("-lfrom-{place}")]);
        }
        // As `docs/system-dependencies.md` says of an exact version.
        assert_matches!(
            probe("installed", "=1.2.0"),
            Err(PkgConfigError::VersionMismatch { installed: Some(version), .. })
                if version == "1.2"
        );
    }

    #[test]
    fn convert_partial_versions_name_a_series() {
        let pairs = |raw: &str| {
            convert_requirement(raw)
                .unwrap()
                .into_iter()
                .map(|(op, v)| format!("{op} {v}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(pairs("=1.2"), [">= 1.2", "< 1.3"]);
        assert_eq!(pairs("=1"), [">= 1", "< 2"]);
        assert_eq!(pairs(">1.2"), [">= 1.3"]);
        assert_eq!(pairs(">1"), [">= 2"]);
        assert_eq!(pairs("<=1.2"), ["< 1.3"]);
        assert_eq!(pairs("<=1"), ["< 2"]);
        let max = u64::MAX;
        let past_max = "18446744073709551616";
        assert_eq!(pairs(&format!(">{max}")), [format!(">= {past_max}")]);
        assert_eq!(pairs(&format!(">{max}.{max}")), [format!(">= {past_max}")]);
        assert!(pairs(&format!("<={max}")).is_empty());
        assert_eq!(pairs("=1.2.3"), ["= 1.2.3"]);
        assert_eq!(pairs(">1.2.3"), ["> 1.2.3"]);
        assert_eq!(pairs("<=1.2.3"), ["<= 1.2.3"]);
        assert_eq!(pairs("^1.2.3"), [">= 1.2.3", "< 2"]);
    }

    #[test]
    fn convert_space_separated_comparators() {
        let pairs = convert_requirement(">=1.2 <2").unwrap();
        assert_eq!(
            pairs,
            vec![
                (">=".to_owned(), "1.2".to_owned()),
                ("<".to_owned(), "2".to_owned()),
            ]
        );
    }

    #[test]
    fn convert_rejects_non_semver_input() {
        assert!(convert_requirement("vendor-special-1.0").is_none());
    }

    #[test]
    fn convert_version_upper_bounds_handle_u64_ceiling() {
        // A component at the u64 ceiling carries into the next-higher
        // component instead of overflowing (debug panic / release
        // wrap) or being dropped into an over-broad range.  The `<`
        // bound is omitted only when the major itself is saturated.
        let max = u64::MAX;

        // Minor at the ceiling ⇒ next major: `~1.MAX` / `1.MAX.*` mean
        // `< 2`, still excluding 2.x as the SemVer range requires.
        let tilde_minor = convert_requirement(&format!("~1.{max}")).unwrap();
        assert!(
            tilde_minor.iter().any(|(op, v)| op == "<" && v == "2"),
            "{tilde_minor:?}"
        );
        let wildcard_minor = convert_requirement(&format!("1.{max}.*")).unwrap();
        assert!(
            wildcard_minor.iter().any(|(op, v)| op == "<" && v == "2"),
            "{wildcard_minor:?}"
        );

        // Major at the ceiling ⇒ no representable upper bound, so the
        // `<` constraint is omitted (only `>=` remains).
        let wildcard_major = convert_requirement(&format!("{max}.*")).unwrap();
        assert!(
            wildcard_major.iter().all(|(op, _)| op != "<"),
            "{wildcard_major:?}"
        );
        assert!(wildcard_major.iter().any(|(op, _)| op == ">="));
        let tilde_major = convert_requirement(&format!("~{max}")).unwrap();
        assert!(
            tilde_major.iter().all(|(op, _)| op != "<"),
            "{tilde_major:?}"
        );

        // A representable tilde still emits its bounded `<` upper.
        let normal = convert_requirement("~1.2").unwrap();
        assert!(normal.iter().any(|(op, v)| op == "<" && v == "1.3"));
    }

    #[test]
    fn convert_caret_upper_bounds_handle_u64_ceiling() {
        // Caret reuses the shared kernel, so a component at the u64
        // ceiling carries into the next-higher one instead of
        // saturating into an empty / over-broad range; the `<` bound
        // is omitted only when the major itself is saturated.
        let max = u64::MAX;

        // Minor at the ceiling ⇒ next major: `^0.MAX` means `< 1`.
        let minor = convert_requirement(&format!("^0.{max}")).unwrap();
        assert!(
            minor.iter().any(|(op, v)| op == "<" && v == "1"),
            "{minor:?}"
        );

        // Patch at the ceiling ⇒ next minor: `^0.0.MAX` means `< 0.1`.
        let patch = convert_requirement(&format!("^0.0.{max}")).unwrap();
        assert!(
            patch.iter().any(|(op, v)| op == "<" && v == "0.1"),
            "{patch:?}"
        );

        // Major at the ceiling ⇒ no representable upper bound, so only
        // `>=` remains.
        let major = convert_requirement(&format!("^{max}")).unwrap();
        assert!(major.iter().all(|(op, _)| op != "<"), "{major:?}");
        assert!(major.iter().any(|(op, _)| op == ">="));
    }

    #[test]
    fn build_constraints_emits_bare_name_when_requirement_empty() {
        let argv = build_constraints("zlib", "").unwrap();
        assert_eq!(argv, vec![OsString::from("zlib")]);
    }

    #[test]
    fn build_constraints_treats_wildcard_as_unconstrained() {
        let argv = build_constraints("zlib", "*").unwrap();
        assert_eq!(argv, vec![OsString::from("zlib")]);
    }

    #[test]
    fn build_constraints_emits_name_op_version_for_caret() {
        let argv = build_constraints("zlib", "^1.2").unwrap();
        assert_eq!(
            argv,
            vec![
                OsString::from("zlib"),
                OsString::from("zlib"),
                OsString::from(">="),
                OsString::from("1.2"),
                OsString::from("zlib"),
                OsString::from("<"),
                OsString::from("2"),
            ]
        );
    }

    #[test]
    fn build_constraints_forwards_raw_for_pkg_config_native_syntax() {
        // `1.0.1f` is not SemVer, so the pair goes through as written.
        let argv = build_constraints("openssl", ">= 1.0.1f").unwrap();
        assert_eq!(
            argv,
            ["openssl", "openssl", ">=", "1.0.1f"].map(OsString::from)
        );
        for op in ["=", "!=", "<", "<=", ">", ">="] {
            let version = "a_1+2-3~4.B";
            let argv = build_constraints("openssl", &format!("{op} {version}")).unwrap();
            assert_eq!(
                argv,
                ["openssl", "openssl", op, version].map(OsString::from)
            );
        }
    }

    #[test]
    fn build_constraints_repeats_module_name_per_raw_constraint_pair() {
        // A raw multi-pair requirement must expand to
        // `name op ver name op ver`; a single leading name would
        // make pkg-config read the second operator as a module.
        let argv = build_constraints("openssl", ">= 1.0.1f < 3.0.0z").unwrap();
        assert_eq!(
            argv,
            vec![
                OsString::from("openssl"),
                OsString::from("openssl"),
                OsString::from(">="),
                OsString::from("1.0.1f"),
                OsString::from("openssl"),
                OsString::from("<"),
                OsString::from("3.0.0z"),
            ]
        );
    }

    #[test]
    fn build_constraints_rejects_raw_tokens_that_are_not_op_version_pairs() {
        // Odd token count: a trailing dangling operator.
        build_constraints("openssl", ">= 1.0.1f <").unwrap_err();
        // Even count but the pair does not start with an operator.
        build_constraints("openssl", "one two").unwrap_err();
    }

    #[test]
    fn build_constraints_rejects_option_shaped_version_operand() {
        for requirement in [
            ">= --log-file=x",
            ">= -x",
            ">= 1.0 < --log-file=x",
            // A comma starts another module, which a path names a file as.
            ">= 0,/tmp/x.pc",
            ">= 1.0,x",
        ] {
            let err = build_constraints("zlib", requirement).unwrap_err();
            assert_matches!(
                err,
                PkgConfigError::InvalidVersionRequirement { .. },
                "{requirement}: {err:?}"
            );
        }
    }

    #[test]
    fn build_constraints_rejects_single_unrecognized_token() {
        let err = build_constraints("openssl", "weird-token").unwrap_err();
        match err {
            PkgConfigError::InvalidVersionRequirement { name, requirement } => {
                assert_eq!(name, "openssl");
                assert_eq!(requirement, "weird-token");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn build_constraints_rejects_operator_only_requirement() {
        // A bare operator has no version to compare against;
        // forwarding it would hand pkg-config a malformed module
        // list, so it is rejected up front.
        let err = build_constraints("openssl", ">=").unwrap_err();
        match err {
            PkgConfigError::InvalidVersionRequirement { name, requirement } => {
                assert_eq!(name, "openssl");
                assert_eq!(requirement, ">=");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn build_constraints_treats_whitespace_only_requirement_as_empty() {
        let argv = build_constraints("zlib", "   ").unwrap();
        assert_eq!(argv, vec![OsString::from("zlib")]);
    }

    #[test]
    fn classify_routes_include_dirs_to_system_bucket() {
        let flags = classify_cflag_tokens(vec![
            "-I/opt/zlib/include".to_owned(),
            "-pthread".to_owned(),
        ])
        .unwrap();
        assert_eq!(
            flags.system_include_dirs,
            vec![Utf8PathBuf::from("/opt/zlib/include")]
        );
        assert!(flags.include_dirs.is_empty());
        assert_eq!(flags.extra_compile_args, vec!["-pthread".to_owned()]);
    }

    #[test]
    fn classify_keeps_default_search_dirs_in_plain_include_bucket() {
        let flags = classify_cflag_tokens(vec![
            "-I/usr/include".to_owned(),
            "-I/usr/local/include".to_owned(),
            "-I/opt/zlib/include".to_owned(),
        ])
        .unwrap();
        assert_eq!(
            flags.include_dirs,
            vec![
                Utf8PathBuf::from("/usr/include"),
                Utf8PathBuf::from("/usr/local/include"),
            ]
        );
        assert_eq!(
            flags.system_include_dirs,
            vec![Utf8PathBuf::from("/opt/zlib/include")]
        );
    }

    #[test]
    fn classify_knows_a_default_search_dir_with_extra_slashes() {
        for dir in ["/usr/include/", "/usr//include", "/usr/local/include/"] {
            let flags = classify_cflag_tokens(vec![format!("-I{dir}")]).unwrap();
            assert_eq!(flags.include_dirs, [Utf8PathBuf::from(dir)]);
            assert!(flags.system_include_dirs.is_empty(), "{dir}");
        }
    }

    /// A `.pc` file with `prefix=${pcfiledir}/../..` gives such a path.
    #[cfg(unix)]
    #[test]
    fn classify_knows_usr_include_by_another_path() {
        if !Utf8Path::new("/usr/include").is_dir() {
            eprintln!("skipping: this system has no /usr/include");
            return;
        }
        let dir = assert_fs::TempDir::new().unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink("/usr/include", &link).unwrap();
        let link = link.to_str().unwrap();
        let depth = std::env::current_dir().unwrap().components().count() - 1;
        let relative = "../".repeat(depth) + "usr/include";
        for (path, plain) in [
            ("/../usr/include", true),
            (link, true),
            (&relative, false),
            ("/usr", false),
        ] {
            let flags = classify_cflag_tokens(vec![format!("-I{path}")]).unwrap();
            assert_eq!(flags.include_dirs.is_empty(), !plain, "{path}");
            assert_eq!(flags.system_include_dirs.is_empty(), plain, "{path}");
        }
    }

    #[test]
    fn classify_dedups_include_dirs_and_accepts_detached_paths() {
        let flags = classify_cflag_tokens(vec![
            "-I".to_owned(),
            "/opt/x/include".to_owned(),
            "-I/opt/x/include".to_owned(),
        ])
        .unwrap();
        assert_eq!(
            flags.system_include_dirs,
            vec![Utf8PathBuf::from("/opt/x/include")]
        );
    }

    #[test]
    fn classify_keeps_the_order_of_directories_and_of_every_other_flag() {
        let tokens = [
            "-UB",
            "-I/z",
            "-DB=1",
            "-I/usr/local/include",
            "-I/a",
            "-DA",
            "-I",
            "/z",
            "-DB=1",
            "-I/usr/include",
            "-I/usr/local/include",
            "-pthread",
        ];
        let flags = classify_cflag_tokens(tokens.map(str::to_owned).to_vec()).unwrap();
        assert_eq!(flags.system_include_dirs, ["/z", "/a"]);
        assert_eq!(flags.include_dirs, ["/usr/local/include", "/usr/include"]);
        let others = ["-UB", "-DB=1", "-DA", "-DB=1", "-pthread"];
        assert_eq!(flags.extra_compile_args, others);
    }

    #[test]
    fn classify_rejects_trailing_include_flag() {
        assert!(classify_cflag_tokens(vec!["-I".to_owned()]).is_err());
    }
}
