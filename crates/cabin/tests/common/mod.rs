//! Shared test-support harness for Cabin's integration test
//! binaries (`cli.rs`, `cabin_check.rs`, `cabin_examples.rs`).
//!
//! This module exists so the `cabin()` command builder - and in
//! particular its environment-scrub list, which is the harness's
//! reproducibility contract - lives in exactly one place.  Each test
//! binary declares `mod common;` and the file is compiled as a
//! private submodule of that binary (Cargo does not treat
//! `tests/common/mod.rs` as its own test target).
//!
//! Each test binary uses a different subset of these helpers, so
//! the per-binary `dead_code` lint is silenced here.
#![allow(dead_code)]

use assert_cmd::Command;
use assert_fs::TempDir;
use cabin_build::Dialect;

mod fake_ports;
mod foundation_port_smoke;
mod ports_registry;

#[allow(unused_imports)]
pub use fake_ports::{FakePortRepo, write_archive as write_upstream_archive};
#[allow(unused_imports)]
pub use foundation_port_smoke::{PortBuildRun, run_port_build_then_run};
#[allow(unused_imports)]
pub use ports_registry::{RegistryConsumer, pinned_ports_registry, stage_ports_registry};

/// Run Git in a disposable checkout, even when a hook supplied a different index.
pub fn git_fixture(root: &std::path::Path, args: &[&str]) {
    Command::new("git")
        .current_dir(root)
        .args(args)
        .env_remove(cabin_env::CABIN_REGISTRY_TOKEN)
        .env_remove(cabin_env::ACTIONS_ID_TOKEN_REQUEST_TOKEN)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env("GIT_DEFAULT_REF_FORMAT", "files")
        .env("GIT_CONFIG_GLOBAL", root.join("absent.gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .assert()
        .success();
}

/// File name of the executable built from `stem` in the host's
/// build dialect (`app` on Unix, `app.exe` on Windows).
pub fn host_exe(stem: &str) -> String {
    Dialect::host_default().executable_name(stem, &cabin_core::TargetPlatform::current())
}

/// File name of the static library built from `stem` in the
/// host's build dialect (`libfmt.a` on Unix, `fmt.lib` on
/// Windows).
pub fn host_static_lib(stem: &str) -> String {
    Dialect::host_default().static_library_name(stem)
}

/// Object-file extension (no leading dot) in the host's build
/// dialect (`o` on Unix, `obj` on Windows).
pub fn host_obj_ext() -> &'static str {
    Dialect::host_default().object_extension()
}

/// Rewrite a `/`-separated expected path substring to use the
/// host path separator so substring assertions over `str` output
/// match Windows backslash paths.  Leaves Unix output unchanged.
///
/// Only for `str`-based assertions (`contains` / `ends_with` over
/// `String`).  Paths compared as `&Path` are already separator
/// agnostic and must not be wrapped.
pub fn host_path(unix_relpath: &str) -> String {
    unix_relpath.replace('/', std::path::MAIN_SEPARATOR_STR)
}

/// Extract the linker driver from the serialized command line of a link,
/// which runs it through `cabin discard <program> -- `.
///
/// Ninja command lines quote a program path that contains spaces,
/// which the Windows MSVC compiler path always does
/// (`"C:\Program Files\...\cl.exe" /nologo ...`).  On Unix the
/// program is an unquoted leading token.  Splitting on whitespace
/// and taking `[0]` breaks on the quoted Windows form, so link
/// tests use this instead.
pub fn program_from_command(cmd: &str) -> String {
    let cmd = cmd.split_once(" -- ").unwrap().1;
    if let Some(rest) = cmd.strip_prefix('"')
        && let Some(end) = rest.find('"')
    {
        return rest[..end].to_owned();
    }
    cmd.split_whitespace().next().unwrap_or("").to_owned()
}

/// Compiler flag the host dialect emits to select the C++
/// standard (`-std=c++17` on GCC/Clang, `/std:c++17` on MSVC).
pub fn host_std_cxx_flag() -> &'static str {
    match Dialect::host_default() {
        Dialect::GnuLike => "-std=c++17",
        Dialect::Msvc => "/std:c++17",
    }
}

/// Compiler flag the host dialect emits for a release-optimized
/// build (`-O3` on GCC/Clang, `/O2` on MSVC).
pub fn host_release_opt_flag() -> &'static str {
    match Dialect::host_default() {
        Dialect::GnuLike => "-O3",
        Dialect::Msvc => "/O2",
    }
}

/// Compiler flag the host dialect emits for an unoptimized build
/// (`-O0` on GCC/Clang, `/Od` on MSVC).  Used by negative
/// assertions so they stay meaningful on every host.
pub fn host_no_opt_flag() -> &'static str {
    match Dialect::host_default() {
        Dialect::GnuLike => "-O0",
        Dialect::Msvc => "/Od",
    }
}

/// Compiler flag the host dialect emits to define `NDEBUG`
/// (`-DNDEBUG` on GCC/Clang, `/DNDEBUG` on MSVC).
pub fn host_define_ndebug_flag() -> &'static str {
    match Dialect::host_default() {
        Dialect::GnuLike => "-DNDEBUG",
        Dialect::Msvc => "/DNDEBUG",
    }
}

/// Compiler flag the host dialect emits to embed debug info
/// (`-g` on GCC/Clang, `/Z7` on MSVC).
pub fn host_debug_info_flag() -> &'static str {
    match Dialect::host_default() {
        Dialect::GnuLike => "-g",
        Dialect::Msvc => "/Z7",
    }
}

/// Substring of the OS error a host emits when a manifest read
/// targets a directory (`Is a directory` on Unix,
/// `Access is denied` on Windows).  Diagnostics tests assert the
/// real platform string rather than a tautology.
pub fn manifest_dir_read_error() -> &'static str {
    if cfg!(windows) {
        "Access is denied"
    } else {
        "Is a directory"
    }
}

/// `Command` builder pointed at the test-built `cabin` binary, with
/// the full environment scrub every integration test relies on so a
/// test only ever sees the inputs it sets explicitly.
///
/// Tests that exercise env precedence opt back in by calling
/// `.env(KEY, VALUE)` *after* this helper: `assert_cmd` applies env
/// mutations in declaration order, so a later `.env(...)` overrides
/// an `.env_remove(...)` or `.env(...)` here.
pub fn cabin() -> Command {
    let mut cmd = Command::cargo_bin("cabin").expect("the `cabin` binary should be built by cargo");
    // Isolate every integration test from a developer's own
    // `~/.config/cabin/config.toml`.  Tests that exercise config
    // discovery re-enable it with `.env_remove("CABIN_NO_CONFIG")`;
    // a `CABIN_CONFIG_HOME` alone does not.
    cmd.env("CABIN_NO_CONFIG", "1").env_remove("CABIN_CONFIG");
    // `CABIN_CONFIG_HOME` is pinned, not removed: `CABIN_NO_CONFIG`
    // disables only config-file discovery, and the credential store
    // still resolves a config home (see `pin_test_user_config_home`).
    pin_test_user_config_home(&mut cmd);
    for key in [
        "CC",
        "CXX",
        "AR",
        "HOST_CC",
        "HOST_CXX",
        "HOST_AR",
        "NINJA",
        "CFLAGS",
        "CXXFLAGS",
        // CPPFLAGS is read by the build orchestration layer
        // and merged into per-package compile flags.  Strip it
        // so a developer's `CPPFLAGS=-I/opt/...` shell state
        // cannot bleed into golden output or verbose-on-stderr
        // assertions.
        "CPPFLAGS",
        "LDFLAGS",
        "CABIN_BUILD_DIR",
        "CABIN_BUILD_JOBS",
        "CABIN_NET_OFFLINE",
        // Strip the resolver preference override so tests observe the
        // built-in `fallback` default; env-precedence tests opt back in
        // by setting it explicitly after calling `cabin()`.
        "CABIN_RESOLVER_INCOMPATIBLE_STANDARDS",
        // Strip the registry-token override so a developer's real
        // credential can never authenticate (or leak into) a test's
        // registry traffic; auth tests set it explicitly.
        "CABIN_REGISTRY_TOKEN",
        // Strip the GitHub OAuth base override so login tests only
        // ever contact the mock they point it at explicitly.
        "CABIN_GITHUB_OAUTH_URL",
        // The repository's own CI runs inside GitHub Actions, where
        // `GITHUB_ACTIONS=true` is ambient: without this strip, every
        // tokenless mutation test would take the trusted-publishing
        // detection path in CI and behave differently than locally.
        // Trusted-publishing tests set all three explicitly.
        "GITHUB_ACTIONS",
        "ACTIONS_ID_TOKEN_REQUEST_URL",
        "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
        "CABIN_COMPILER_WRAPPER",
        // Ninja's progress prefix, which Cabin's `Compiling` lines parse.
        "NINJA_STATUS",
        "CABIN_CACHE_DIR",
        // `CABIN_CACHE_HOME` redirects the per-user cache home;
        // strip it so a developer's environment can't bleed into
        // tests that observe cache state.  Tests that exercise cache
        // traffic pass an explicit `--cache-dir` instead.
        "CABIN_CACHE_HOME",
        "CABIN_FMT",
        "CABIN_TIDY",
        // A pkg-config lookup reads `CABIN_PKG_CONFIG`
        // and Cabin passes the rest of the standard pkg-config
        // environment through to its child process.  Strip every
        // one of them so an integration test sees only the
        // overrides it sets explicitly.
        "CABIN_PKG_CONFIG",
        "PKG_CONFIG_PATH",
        "PKG_CONFIG_LIBDIR",
        "PKG_CONFIG_SYSROOT_DIR",
        // Git can pass command-line settings through a hook and
        // override the fixture checkout's own core.ignoreCase.
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        // Automatic color detection honors `NO_COLOR` (termcolor) and
        // `CLICOLOR` / `CLICOLOR_FORCE` (clap's anstream).  Strip them
        // so a developer's shell configuration cannot change what
        // `auto` resolves to.
        "NO_COLOR",
        "CLICOLOR",
        "CLICOLOR_FORCE",
        "CABIN_TERM_VERBOSE",
        "CABIN_TERM_QUIET",
        // A developer's trace capture would add a stderr line and
        // trace files to every test; trace tests set both explicitly.
        "CABIN_TRACE_DIR",
        "CABIN_TRACE_FILTER",
    ] {
        cmd.env_remove(key);
    }
    // Force no color so substring assertions stay byte-stable
    // whether or not the harness's stderr is a terminal.  Tests
    // that exercise the color contract (in `mod color_control`)
    // override this with `--color` or `CABIN_TERM_COLOR`.
    cmd.env("CABIN_TERM_COLOR", "never");
    pin_test_cache_home(&mut cmd);
    cmd
}

/// Stderr with miette's line wrapping joined back together.  The
/// renderer breaks long messages at the render width, and the break
/// point follows incidental lengths (temp-dir paths, server ports),
/// so a test asserting on quoted third-party text must not depend on
/// where the wrap falls.
pub fn stderr_with_wrapping_joined(assert: &assert_cmd::assert::Assert) -> String {
    String::from_utf8_lossy(&assert.get_output().stderr).replace(['\r', '\n', '│', ' '], "")
}

/// Pin `CABIN_CACHE_HOME` to an empty temp directory.  Tests
/// routinely strip `HOME` for config isolation, which would
/// otherwise leave the user-global cache fallback
/// (`$CABIN_CACHE_HOME` ▶ `$XDG_CACHE_HOME/cabin` ▶
/// `$HOME/.cache/cabin`) with nothing to resolve to in CI,
/// where `XDG_CACHE_HOME` is unset.  A command that reads an index over
/// HTTP saves its documents there, so no two tests may share it.
pub fn pin_test_cache_home(cmd: &mut Command) {
    CACHE_HOME.with(|home| {
        cmd.env("CABIN_CACHE_HOME", home.path());
    });
}

thread_local! {
    /// The pinned config home, one per test thread.  A freshly
    /// created directory is empty by construction, so nothing has to
    /// wipe a shared path - which is what makes this safe under a
    /// process-per-test runner (`cargo nextest`), where a wipe of one
    /// fixed path would race every sibling process using it.  The
    /// guard is dropped when the thread ends, so a run leaves no
    /// directories behind.
    static USER_CONFIG_HOME: TempDir =
        TempDir::new().expect("create the test config home");

    /// The pinned cache home, in the same way.
    static CACHE_HOME: TempDir = TempDir::new().expect("create the test cache home");
}

/// Pin `CABIN_CONFIG_HOME` to an empty temp directory so the
/// credential store (which falls back to the *platform* config home
/// when the variable is unset) can never observe or mutate a
/// developer's real `credentials.toml`.  Tests that exercise
/// credentials or config discovery point the variable at their own
/// fixture home instead.
pub fn pin_test_user_config_home(cmd: &mut Command) {
    USER_CONFIG_HOME.with(|home| {
        cmd.env("CABIN_CONFIG_HOME", home.path());
    });
}

/// Whether each run of Ninja that `cabin -v` started had nothing to do.
pub fn idle(stderr: &str) -> bool {
    let runs = stderr.matches("ninja: Entering directory").count();
    runs > 0 && stderr.matches("ninja: no work to do.").count() == runs
}

pub fn command_exists(name: &str) -> bool {
    which::which(name).is_ok()
}

/// Whether Ninja is available on `PATH`.  Cabin invokes Ninja
/// directly for every `cabin build` / `cabin test` integration
/// test that produces real artifacts.
pub fn ninja_available() -> bool {
    command_exists("ninja")
}

/// Whether a C compiler Cabin can drive is available - `cc` /
/// `clang` / `gcc` on `PATH`, or MSVC `cl` on Windows (see
/// [`msvc_cl_available`]).
pub fn c_compiler_available() -> bool {
    ["cc", "clang", "gcc"]
        .iter()
        .any(|name| command_exists(name))
        || msvc_cl_available()
}

/// Whether a C++ compiler Cabin can drive is available - `c++` /
/// `clang++` / `g++` on `PATH`, or MSVC `cl` on Windows (which
/// compiles both C and C++; see [`msvc_cl_available`]).
pub fn cxx_compiler_available() -> bool {
    ["c++", "clang++", "g++"]
        .iter()
        .any(|name| command_exists(name))
        || msvc_cl_available()
}

/// Whether the MSVC `cl.exe` compiler is usable on Windows -
/// either on `PATH` (an activated Developer environment) or
/// auto-discoverable the same way Cabin finds it (via
/// `find-msvc-tools`). `cl` drives both C and C++, so it counts
/// for both compiler probes.  Always `false` off Windows.
///
/// This mirrors the resolver's `cl` lookup exactly
/// (`resolve.rs`: `search_path("cl")` then `msvc_tool_path("cl")`)
/// so the probe reports availability precisely when the resolver
/// can resolve a compiler. `clang-cl` is intentionally *not*
/// counted: the resolver's fallback list never tries it, so
/// counting it here would let `require_*` pass and then fail
/// later at toolchain resolution.
fn msvc_cl_available() -> bool {
    cfg!(windows) && (command_exists("cl") || cabin_toolchain::msvc::msvc_tool_path("cl").is_some())
}

/// Whether the integration tests that build C++ targets via
/// real Ninja can run.  Use this for tests that link only C++
/// translation units.  Tests that touch C must use
/// [`c_and_cxx_build_tools_available`] instead.
pub fn cxx_build_tools_available() -> bool {
    ninja_available() && cxx_compiler_available()
}

/// Whether the integration tests that build *both* C/C++
/// targets via real Ninja can run.  Required by every test that
/// compiles `.c` sources alongside C++ sources.
pub fn c_and_cxx_build_tools_available() -> bool {
    ninja_available() && c_compiler_available() && cxx_compiler_available()
}

/// Assert that the full C/C++ build toolchain (Ninja + a C
/// compiler + a C++ compiler) is on `PATH`, failing the test if
/// any of it is missing.  Tests that build `.c` sources call this
/// instead of skipping on missing tools, so a host with a broken
/// toolchain reds the suite rather than silently going green.  See
/// [`c_and_cxx_build_tools_available`].
pub fn require_c_and_cxx_build_tools() {
    let mut missing = Vec::new();
    if !ninja_available() {
        missing.push("ninja");
    }
    if !c_compiler_available() {
        missing.push("a C compiler (cc/clang/gcc)");
    }
    if !cxx_compiler_available() {
        missing.push("a C++ compiler (c++/clang++/g++)");
    }
    assert!(
        c_and_cxx_build_tools_available(),
        "C/C++ build tools required for this test are missing on PATH: {}; install them",
        missing.join(", "),
    );
}

/// Assert that the C++ build toolchain (Ninja + a C++ compiler) is
/// available, failing the test if either is missing.  Tests that
/// build C++ targets call this instead of skipping on missing
/// tools, so a host with a broken toolchain reds the suite rather
/// than silently going green.  See [`cxx_build_tools_available`].
pub fn require_cxx_build_tools() {
    let mut missing = Vec::new();
    if !ninja_available() {
        missing.push("ninja");
    }
    if !cxx_compiler_available() {
        missing.push("a C++ compiler (c++/clang++/g++)");
    }
    assert!(
        cxx_build_tools_available(),
        "C++ build tools required for this test are missing on PATH: {}; install them",
        missing.join(", "),
    );
}
