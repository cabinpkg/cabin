//! `CABIN_*` environment variable name constants and the typed
//! builder for the `cabin run` / `cabin test` package-execution
//! overlay.
//!
//! Cabin is Cargo-inspired (not Cargo-compatible): the env vars
//! it reads on the *input* side and the env vars it sets on the
//! *output* side both follow Cargo's naming conventions where
//! the semantics line up, and diverge with `CABIN_*` names where
//! Cabin's C/C++ semantics differ.  This crate is the single
//! source of truth for both halves so the rest of the codebase
//! agrees on names.
//!
//! Crate boundaries:
//! - this crate must not run processes, read configuration
//!   files, or touch the filesystem (it may edit the environment of a
//!   [`Command`] that another crate starts);
//! - it must not depend on `cabin`, `cabin-build`, or other
//!   higher-level crates that would create cyclic dependencies;
//! - it consumes typed inputs and produces typed outputs (the
//!   orchestration layer is responsible for mapping resolved
//!   values into [`PackageEnvInputs`]).
//!
//! ## Read-side env vars
//!
//! Every `CABIN_*` variable the `cabin` binary reads has a
//! `pub const` name here, as do the GitHub Actions runner
//! variables trusted publishing reads and the `CABIN_*` variables
//! only the repository's `xtask-registry-admin` tooling reads.
//! Readers look values up through `std::env` or an injected lookup
//! closure (tests); this crate reads no environment itself.
//!
//! ## Run / test overlay
//!
//! `cabin run` and `cabin test` inject exactly the same small,
//! stable set of package-execution variables built by
//! [`package_env`].  The overlay is layered on top of the
//! inherited environment; it never clears the user's `PATH`,
//! `LANG`, etc.
//!
//! ## Build-script environment
//!
//! A package's build script gets the opposite: [`build_script_env`]
//! builds its whole environment, and of the inherited one keeps
//! only the variables [`build_script`] names.

pub mod build_flags;
pub mod build_script;

pub use build_flags::{
    CFLAGS, CPPFLAGS, CXXFLAGS, EnvBuildFlags, EnvBuildFlagsError, LDFLAGS, parse_env_build_flags,
    split_flag_text,
};
pub use build_script::{
    BuildScriptEnvError, BuildScriptEnvInputs, BuildScriptToolchain, build_script_env,
};

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::process::Command;

use thiserror::Error;

// ---------------------------------------------------------------------------
// Read-side env var name constants
// ---------------------------------------------------------------------------

/// Path to a single explicit Cabin config file.  When set, no
/// other config files are loaded.
pub const CABIN_CONFIG: &str = "CABIN_CONFIG";

/// Override for the per-user config home (the directory under
/// which Cabin looks for `config.toml`).  Honored by the
/// `cabin-config` crate's discovery layer.
pub const CABIN_CONFIG_HOME: &str = "CABIN_CONFIG_HOME";

/// When truthy, Cabin loads no config files at all.  Used by the
/// integration test harness so a developer's
/// `~/.config/cabin/config.toml` cannot leak into tests.
pub const CABIN_NO_CONFIG: &str = "CABIN_NO_CONFIG";

/// Build output directory.  Honored by commands that write to,
/// read from, or deliberately exclude the build directory:
/// `cabin build`, `cabin clean`, `cabin run`, `cabin test`,
/// `cabin fmt`, and `cabin tidy`.
///
/// Precedence: CLI flag (`--build-dir`) > env var > config
/// (`[paths] build-dir`) > `build` in the workspace root.
pub const CABIN_BUILD_DIR: &str = "CABIN_BUILD_DIR";

/// Override for the artifact cache directory for a single
/// invocation.  Honored by every command that resolves an
/// artifact cache.  Wins over `CABIN_CACHE_HOME` and the platform
/// fallbacks below it.
pub const CABIN_CACHE_DIR: &str = "CABIN_CACHE_DIR";

/// Override for the per-user cache home - the directory cabin's
/// global cache lives under.  Defaults to the platform user cache
/// directory with a `cabin` suffix (`$XDG_CACHE_HOME/cabin` /
/// `~/.cache/cabin` on Linux).  Mirrors the precedence shape
/// `CABIN_CONFIG_HOME` uses for the per-user config home.
///
/// Distinct from `CABIN_CACHE_DIR`: use `CABIN_CACHE_HOME` to
/// relocate the *user* cache home (every project's cache moves
/// together); use `CABIN_CACHE_DIR` to point a single invocation
/// at a specific cache directory.
pub const CABIN_CACHE_HOME: &str = "CABIN_CACHE_HOME";

/// Forbid network access for this invocation when truthy (see
/// [`parse_bool`]).  Equivalent to passing `--offline`, which has
/// no negative form, so the CLI cannot re-enable the network.
pub const CABIN_NET_OFFLINE: &str = "CABIN_NET_OFFLINE";

/// Compiler-cache wrapper selector: a wrapper command such as
/// `ccache` or `sccache`, or `none` / `off` / `disabled`.  Honored
/// by `cabin-toolchain`'s wrapper resolver.
pub const CABIN_COMPILER_WRAPPER: &str = "CABIN_COMPILER_WRAPPER";

/// Override for the `clang-format` executable Cabin spawns
/// from `cabin fmt`.  When set and non-empty, the value is
/// used verbatim (typically an absolute path) and the `PATH`
/// lookup is skipped.  When unset, Cabin spawns `clang-format`
/// from `PATH`.
pub const CABIN_FMT: &str = "CABIN_FMT";

/// Override for the `run-clang-tidy` executable Cabin spawns
/// from `cabin tidy`.  Same shape as [`CABIN_FMT`]: when set and
/// non-empty the value is used verbatim and the `PATH` lookup is
/// skipped, otherwise Cabin resolves `run-clang-tidy` against
/// `PATH`.
pub const CABIN_TIDY: &str = "CABIN_TIDY";

/// Override for the `pkg-config` executable Cabin spawns for a build
/// script's `pkg-config` lines; same semantics as [`CABIN_FMT`].
/// Cabin only invokes `pkg-config` when the report of a build script,
/// saved or new, has such a line.
pub const CABIN_PKG_CONFIG: &str = "CABIN_PKG_CONFIG";

/// Bearer token override for the remote-registry client.  When set
/// to a non-empty value it wins over any `credentials.toml` entry
/// for the origins it applies to: the default hosted registry, and a
/// loopback origin the user themselves chose (`--index-url` or
/// user-level config).  Every other registry uses `credentials.toml`,
/// and so does a loopback origin a checked-out project's
/// `.cabin/config.toml` or a `[source-replacement]` hop picked: the
/// override carries no origin key of its own, so serving it to a
/// project-picked origin would hand the credential to that project.
/// Read by the `cabin-credentials` crate, and by the repository's own
/// maintainer tooling (`xtask-registry-admin`) as the operator
/// credential for the hosted registry's admin endpoints.
pub const CABIN_REGISTRY_TOKEN: &str = "CABIN_REGISTRY_TOKEN";

/// Base URL of the GitHub OAuth host `cabin login`'s device flow
/// contacts, `https://github.com` when unset or empty.  A test seam:
/// integration tests point it at a loopback mock so the flow runs
/// without the network.  Cleartext is refused beyond loopback hosts -
/// the flow's responses carry the GitHub access token.
pub const CABIN_GITHUB_OAUTH_URL: &str = "CABIN_GITHUB_OAUTH_URL";

/// GitHub Actions' own "am I running under Actions" marker, always
/// `true` there.  Not a `CABIN_*` variable: the runner sets it, Cabin
/// only reads it - to decide whether the trusted-publishing
/// auto-exchange applies and whether a publish verification record
/// names a CI run.
pub const GITHUB_ACTIONS: &str = "GITHUB_ACTIONS";

/// The `<owner>/<repo>` of a GitHub Actions run, which a publish
/// verification record names (with [`GITHUB_SHA`], [`GITHUB_RUN_ID`]
/// and [`GITHUB_RUN_ATTEMPT`]).  Set by the runner, read by Cabin.
pub const GITHUB_REPOSITORY: &str = "GITHUB_REPOSITORY";

/// The commit a GitHub Actions run checked out.  Set by the runner.
pub const GITHUB_SHA: &str = "GITHUB_SHA";

/// The id of a GitHub Actions workflow run, shared by its jobs and its
/// re-runs.  Set by the runner.
pub const GITHUB_RUN_ID: &str = "GITHUB_RUN_ID";

/// The attempt number of a GitHub Actions workflow run, `1` before any
/// re-run.  Set by the runner.
pub const GITHUB_RUN_ATTEMPT: &str = "GITHUB_RUN_ATTEMPT";

/// The GitHub Actions runner's OIDC token endpoint, present only when
/// the workflow grants `permissions: id-token: write`.  Set by the
/// runner, read (never set) by Cabin's trusted-publishing
/// auto-exchange.
pub const ACTIONS_ID_TOKEN_REQUEST_URL: &str = "ACTIONS_ID_TOKEN_REQUEST_URL";

/// Bearer credential for [`ACTIONS_ID_TOKEN_REQUEST_URL`], set by the
/// runner alongside it.  A secret: spawned tools have it removed from
/// their environment exactly like [`CABIN_REGISTRY_TOKEN`].
pub const ACTIONS_ID_TOKEN_REQUEST_TOKEN: &str = "ACTIONS_ID_TOKEN_REQUEST_TOKEN";

/// Origin of the hosted registry's API, for pointing an operator
/// command at a scratch deployment instead of production.  Read by the
/// repository's own maintainer tooling (`xtask-registry-admin`), never
/// by the shipped `cabin` binary - the client reaches a registry
/// through its index configuration, not through this.  The name lives
/// here because every `CABIN_*` reader in the workspace agrees on
/// names from one place.
pub const CABIN_API_ORIGIN: &str = "CABIN_API_ORIGIN";

/// The registry directory the D1 migration and registry wipe
/// commands, and their launch guard, read, write, and run wrangler
/// in, overriding the one resolved from this checkout; tests set it
/// to point a command at a synthetic registry root.  Read by the
/// repository's own maintainer tooling (`xtask-registry-admin`), never
/// by the shipped `cabin` binary.
pub const CABIN_REGISTRY_DIR: &str = "CABIN_REGISTRY_DIR";

/// Escape hatch for the remote D1 migration apply's confirmation.  Set
/// to exactly `1` to skip the prompt; every refusal behind it still
/// runs, and only `--remote` prompts at all.  Read by the repository's
/// own maintainer tooling (`xtask-registry-admin`), never by the
/// shipped `cabin` binary.
pub const CABIN_MIGRATE_YES: &str = "CABIN_MIGRATE_YES";

/// Escape hatch for the registry wipe's confirmation.  Set to exactly
/// `1` to skip the prompt; the launch guard behind it still runs, and
/// only the remote wipe prompts at all.  Read by the repository's own
/// maintainer tooling (`xtask-registry-admin`), never by the shipped
/// `cabin` binary.
pub const CABIN_WIPE_YES: &str = "CABIN_WIPE_YES";

/// The publisher token the registry smoke test seeds into its local D1
/// state; unset or empty runs only the unauthenticated legs.  Read by
/// the repository's own maintainer tooling (`xtask-registry-smoke`),
/// never by the shipped `cabin` binary.
pub const CABIN_REGISTRY_SMOKE_TOKEN: &str = "CABIN_REGISTRY_SMOKE_TOKEN";

/// Number of parallel jobs the build backend should use: a
/// positive integer; `0` is rejected.
///
/// Precedence: CLI `--jobs` flag > env var > `[build] jobs`
/// config setting > backend default.
pub const CABIN_BUILD_JOBS: &str = "CABIN_BUILD_JOBS";

/// Standard-aware version-preference mode (`allow` or `fallback`).
/// The vocabulary is Cargo's `resolver.incompatible-rust-versions`
/// verbatim.
///
/// Precedence: env var > `[resolver] incompatible-standards` config
/// setting > built-in default (`fallback`).
pub const CABIN_RESOLVER_INCOMPATIBLE_STANDARDS: &str = "CABIN_RESOLVER_INCOMPATIBLE_STANDARDS";

/// Terminal-color selector (`auto`, `always`, or `never`).
/// Honored by the CLI when `--color` is not present.
pub const CABIN_TERM_COLOR: &str = "CABIN_TERM_COLOR";

/// Enable verbose Cabin-owned status output when no `-v` /
/// `--verbose` CLI flag is present.
pub const CABIN_TERM_VERBOSE: &str = "CABIN_TERM_VERBOSE";

/// Suppress Cabin-owned status output when no `-q` /
/// `--quiet` CLI flag is present.
pub const CABIN_TERM_QUIET: &str = "CABIN_TERM_QUIET";

/// Directory that receives this invocation's performance trace and
/// timings summary.  Unset or empty disables tracing.
pub const CABIN_TRACE_DIR: &str = "CABIN_TRACE_DIR";

/// Which spans a trace records, as `tracing-subscriber` `Targets`
/// directives (`info`, `debug`, `cabin_resolver=trace,info`).
/// Read only when [`CABIN_TRACE_DIR`] is set.
pub const CABIN_TRACE_FILTER: &str = "CABIN_TRACE_FILTER";

// ---------------------------------------------------------------------------
// Package-execution env var name constants
// ---------------------------------------------------------------------------
//
// Names set only on `cabin run` / `cabin test` child processes.
// `package_env` also sets `CABIN_BUILD_DIR`, a read-side name above,
// and `cabin clean` reads `CABIN_BUILD_DIRS_IN_USE`.

/// Absolute path to the package's manifest directory.
pub const CABIN_MANIFEST_DIR: &str = "CABIN_MANIFEST_DIR";

/// Absolute path to the package's `cabin.toml` manifest.
pub const CABIN_MANIFEST_PATH: &str = "CABIN_MANIFEST_PATH";

/// Package name in the form the manifest declares.
pub const CABIN_PACKAGE_NAME: &str = "CABIN_PACKAGE_NAME";

/// Resolved package version (`<major>.<minor>.<patch>` plus any
/// pre-release / build suffix exactly as the manifest declares).
pub const CABIN_PACKAGE_VERSION: &str = "CABIN_PACKAGE_VERSION";

/// Active profile name (`dev`, `release`, or any custom
/// profile).
pub const CABIN_PROFILE: &str = "CABIN_PROFILE";

/// Absolute path to the directory holding the active profile's
/// outputs, under the `--target` subtree when one was given.
pub const CABIN_PROFILE_DIR: &str = "CABIN_PROFILE_DIR";

/// The build directories that the `cabin run` and `cabin test`
/// commands a process runs under keep in use until it exits, one per
/// line: a path list would have no room for a build directory spelled
/// with its separator, and Ninja cannot name one spelled with a line
/// break.  A `cabin clean` of one would wait for them forever.
pub const CABIN_BUILD_DIRS_IN_USE: &str = "CABIN_BUILD_DIRS_IN_USE";

// ---------------------------------------------------------------------------
// Package-execution env builder
// ---------------------------------------------------------------------------

/// Inputs for [`package_env`].  The orchestration layer fills
/// this in from already-resolved typed values. `cabin run` and
/// `cabin test` use the same shape - the injected overlay does
/// not depend on whether the target is a binary or a test.
#[derive(Debug, Clone)]
pub struct PackageEnvInputs<'a> {
    /// Manifest directory of the package owning the target.
    pub manifest_dir: &'a std::path::Path,
    /// `cabin.toml` path of the package owning the target.
    pub manifest_path: &'a std::path::Path,
    /// Package name as the manifest declared it.
    pub package_name: &'a str,
    /// Resolved package version.
    pub package_version: &'a str,
    /// Resolved profile name (`dev`, `release`, …).
    pub profile: &'a str,
    /// Resolved build directory, never its `--target` or profile
    /// subtree, so a nested `cabin` resolves the same directory.
    pub build_root: &'a std::path::Path,
    /// Directory holding the profile's outputs.
    pub profile_dir: &'a std::path::Path,
    /// [`CABIN_BUILD_DIRS_IN_USE`] as the spawning `cabin` inherited it.
    pub inherited_build_dirs_in_use: Option<&'a OsStr>,
}

/// Build the `CABIN_*` overlay surfaced to a `cabin run` /
/// `cabin test` child process, ordered by variable name.
#[must_use]
pub fn package_env(inputs: &PackageEnvInputs<'_>) -> BTreeMap<String, OsString> {
    let mut out = BTreeMap::new();
    out.insert(
        CABIN_MANIFEST_DIR.to_owned(),
        inputs.manifest_dir.as_os_str().to_owned(),
    );
    out.insert(
        CABIN_MANIFEST_PATH.to_owned(),
        inputs.manifest_path.as_os_str().to_owned(),
    );
    out.insert(
        CABIN_PACKAGE_NAME.to_owned(),
        OsString::from(inputs.package_name),
    );
    out.insert(
        CABIN_PACKAGE_VERSION.to_owned(),
        OsString::from(inputs.package_version),
    );
    out.insert(CABIN_PROFILE.to_owned(), OsString::from(inputs.profile));
    out.insert(
        CABIN_PROFILE_DIR.to_owned(),
        inputs.profile_dir.as_os_str().to_owned(),
    );
    out.insert(
        CABIN_BUILD_DIR.to_owned(),
        inputs.build_root.as_os_str().to_owned(),
    );
    let mut in_use = OsString::new();
    if let Some(inherited) = inputs
        .inherited_build_dirs_in_use
        .filter(|dirs| !dirs.is_empty())
    {
        in_use.push(inherited);
        in_use.push("\n");
    }
    in_use.push(inputs.build_root);
    out.insert(CABIN_BUILD_DIRS_IN_USE.to_owned(), in_use);
    out
}

// ---------------------------------------------------------------------------
// Programs Cabin starts
// ---------------------------------------------------------------------------

/// Registry credentials (the registry token and the GitHub Actions
/// OIDC request token) are Cabin's input, not that of a program it
/// starts: remove them so that neither the program nor anything it
/// starts can read them.
pub fn without_registry_credentials(command: &mut Command) -> &mut Command {
    command
        .env_remove(CABIN_REGISTRY_TOKEN)
        .env_remove(ACTIONS_ID_TOKEN_REQUEST_TOKEN)
}

/// The program to start for a tool: the value of `var` when `env` has
/// a non-empty one, else `default`, which the spawn looks up on `PATH`.
pub fn resolve_tool_executable<F>(env: F, var: &str, default: &str) -> OsString
where
    F: Fn(&str) -> Option<OsString>,
{
    env(var)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from(default))
}

// ---------------------------------------------------------------------------
// Truthy / boolean parsing for read-side env vars
// ---------------------------------------------------------------------------

/// Whether a raw env-var value should be treated as truthy.
/// `1`, `true`, `yes`, `on` are truthy and `0`, `false`, `no`,
/// `off` are falsy, all ASCII case-insensitive; an empty string is
/// falsy.
///
/// # Errors
/// Returns [`BoolError::Invalid`] when `value` is non-empty and
/// matches none of the recognized truthy or falsy spellings,
/// carrying the offending input string.
pub fn parse_bool(value: &str) -> Result<bool, BoolError> {
    if value.is_empty() {
        return Ok(false);
    }
    let lower = value.to_ascii_lowercase();
    match lower.as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(BoolError::Invalid(value.to_owned())),
    }
}

/// Errors produced by [`parse_bool`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum BoolError {
    /// The string did not match any documented truthy / falsy
    /// spelling.
    #[error("expected one of `1`, `0`, `true`, `false`, `yes`, `no`, `on`, `off`; got `{0}`")]
    Invalid(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn parse_bool_recognizes_documented_truthy_and_falsy_spellings() {
        for v in ["1", "true", "TRUE", "yes", "On"] {
            assert!(parse_bool(v).unwrap(), "expected truthy: {v:?}");
        }
        for v in ["0", "false", "no", "off"] {
            assert!(!parse_bool(v).unwrap(), "expected falsy: {v:?}");
        }
        assert!(!parse_bool("").unwrap());
    }

    #[test]
    fn parse_bool_rejects_unknown_spellings() {
        assert_matches!(parse_bool("maybe"), Err(BoolError::Invalid(_)));
    }

    #[test]
    fn package_env_emits_exactly_the_strict_keys() {
        use std::path::PathBuf;
        let manifest_dir = PathBuf::from("/abs/app");
        let manifest_path = PathBuf::from("/abs/app/cabin.toml");
        let build_root = PathBuf::from("/abs/app/build");
        let profile_dir = PathBuf::from("/abs/app/build/.targets/x86_64-unknown-linux-gnu/dev");
        let env = package_env(&PackageEnvInputs {
            manifest_dir: &manifest_dir,
            manifest_path: &manifest_path,
            package_name: "my-pkg",
            package_version: "0.1.0",
            profile: "dev",
            build_root: &build_root,
            profile_dir: &profile_dir,
            inherited_build_dirs_in_use: None,
        });
        let names: Vec<&str> = env.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            vec![
                CABIN_BUILD_DIR,
                CABIN_BUILD_DIRS_IN_USE,
                CABIN_MANIFEST_DIR,
                CABIN_MANIFEST_PATH,
                CABIN_PACKAGE_NAME,
                CABIN_PACKAGE_VERSION,
                CABIN_PROFILE,
                CABIN_PROFILE_DIR,
            ],
            "package_env must emit exactly the strict keys in BTreeMap order"
        );
        assert_eq!(env.get(CABIN_MANIFEST_DIR).unwrap(), "/abs/app");
        assert_eq!(env.get(CABIN_MANIFEST_PATH).unwrap(), "/abs/app/cabin.toml");
        assert_eq!(env.get(CABIN_PACKAGE_NAME).unwrap(), "my-pkg");
        assert_eq!(env.get(CABIN_PACKAGE_VERSION).unwrap(), "0.1.0");
        assert_eq!(env.get(CABIN_PROFILE).unwrap(), "dev");
        assert_eq!(env.get(CABIN_BUILD_DIR).unwrap(), "/abs/app/build");
        assert_eq!(
            env.get(CABIN_PROFILE_DIR).unwrap(),
            "/abs/app/build/.targets/x86_64-unknown-linux-gnu/dev"
        );
        assert_eq!(env.get(CABIN_BUILD_DIRS_IN_USE).unwrap(), "/abs/app/build");
    }

    #[test]
    fn build_dirs_in_use_extend_the_inherited_list() {
        use std::path::PathBuf;
        // `:` and `;` separate a platform path list's entries.
        let dir = PathBuf::from("/abs/tool");
        let inner = PathBuf::from("/abs/tool/build:dev;x");
        let inherited = OsString::from("/abs/outer/build");
        let env = package_env(&PackageEnvInputs {
            manifest_dir: &dir,
            manifest_path: &dir.join("cabin.toml"),
            package_name: "tool",
            package_version: "0.1.0",
            profile: "dev",
            build_root: &inner,
            profile_dir: &inner.join("dev"),
            inherited_build_dirs_in_use: Some(&inherited),
        });
        assert_eq!(
            env.get(CABIN_BUILD_DIRS_IN_USE).unwrap(),
            "/abs/outer/build\n/abs/tool/build:dev;x"
        );
    }
}
