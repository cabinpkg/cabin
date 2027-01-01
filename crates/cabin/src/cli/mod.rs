use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};

use cabin_build::{PlanRequest, plan};
use cabin_package::scaffold;
use cabin_workspace::PackageGraph;

use crate::completions::CompgenArgs;
use crate::manpages::MangenArgs;

pub(crate) mod add;
pub(crate) mod build_prep;
pub(crate) mod build_script;
pub(crate) mod config;
pub(crate) mod env_flags;
pub(crate) mod explain;
pub(crate) mod fetch_output;
pub(crate) mod fmt;
pub(crate) mod gc;
pub(crate) mod info;
pub(crate) mod install;
pub(crate) mod login;
pub(crate) mod metadata;
pub(crate) mod ninja;
pub(crate) mod patch;
pub(crate) mod pkg_config;
pub(crate) mod remove;
pub(crate) mod run;
pub(crate) mod search;
pub(crate) mod seed;
pub(crate) mod source_tooling;
pub(crate) mod standard_compat;
pub(crate) mod term_color;
pub(crate) mod term_verbosity;
pub(crate) mod test;
pub(crate) mod tidy;
pub(crate) mod tree;
pub(crate) mod trustpub;
pub(crate) mod vendor;
pub(crate) mod version;
pub(crate) mod workspace_prep;
pub(crate) mod yank;

mod build;
mod clean;
mod init;
mod manifest_edit;
mod package;
mod publish_verify;
mod resolve;

use self::build::{BuildMode, build};
use self::clean::clean;
use self::init::{init, new};
use self::package::{package, publish};
use self::resolve::{fetch, resolve, update};

// The build-configuration and artifact/lockfile orchestration layers
// live in `build_prep` / `resolve`; the hub re-exports the entries the
// other command modules consume so their `super::` / `crate::cli::`
// paths stay stable.
pub(crate) use self::build_prep::{
    augment_build_flags, compiler_wrapper_override_from_args, profile_selection_from_flags,
    resolve_per_package_build_flags, resolve_per_package_language_standards,
    resolve_toolchain_layered, toolchain_selection_from_args, workspace_compiler_wrapper_settings,
    workspace_profile_definitions,
};
pub(crate) use self::resolve::{
    ArtifactPipeline, ArtifactPipelineRequest, LockPolicy, enforce_locked_patch_state,
    lockfile_path_for, read_optional_lockfile, run_artifact_pipeline,
};

use crate::cli::fetch_output::emit_fetch_output;
use crate::cli::term_color::CliColorChoice;
use crate::cli::term_verbosity::Reporter;

const LOCKED_HELP: &str = "Leave `cabin.lock` unchanged. Require it and use its pins when resolving registry dependencies";
const FROZEN_HELP: &str = "Like `--locked`, but use only a local index or a saved copy of a URL index, and cached artifacts";

/// Cargo-style color palette for clap's help / error
/// rendering.  Mirrors the ANSI sequences `cargo --help
/// --color always` emits today: bold + bright green for the
/// section headings and the `Usage:` line, bold + bright cyan
/// for literal tokens (the binary name, flag and subcommand
/// names), plain cyan for value placeholders such as
/// `<NAME>` / `[OPTIONS]`, bold + bright red for `error:`
/// labels, and bold + yellow for the highlighted-invalid
/// token inside diagnostic messages.
fn cli_styles() -> clap::builder::Styles {
    use clap::builder::styling::{AnsiColor, Color, Style};

    let header_usage = Style::new()
        .bold()
        .fg_color(Some(Color::Ansi(AnsiColor::BrightGreen)));
    let literal = Style::new()
        .bold()
        .fg_color(Some(Color::Ansi(AnsiColor::BrightCyan)));
    let placeholder = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Cyan)));
    let error = Style::new()
        .bold()
        .fg_color(Some(Color::Ansi(AnsiColor::BrightRed)));
    let invalid = Style::new()
        .bold()
        .fg_color(Some(Color::Ansi(AnsiColor::Yellow)));
    let valid = Style::new()
        .bold()
        .fg_color(Some(Color::Ansi(AnsiColor::BrightGreen)));

    clap::builder::Styles::styled()
        .usage(header_usage)
        .header(header_usage)
        .literal(literal)
        .placeholder(placeholder)
        .error(error)
        .invalid(invalid)
        .valid(valid)
}

/// Top-level help template - mirrors `cargo --help`:
///
/// - the `Options:` block comes before the `Commands:` block
///   so the short list of global flags is on screen first;
/// - the section headings (`Options:`, `Commands:`) carry the
///   same bold + bright-green styling clap applies to
///   `Usage:`.  The embedded ANSI escapes are stripped by
///   anstream when color is disabled (`--color never`,
///   `NO_COLOR`, or a non-TTY stdout).
///
/// `{options}` renders the options block body only.  The
/// subcommand block is omitted because the default `[aliases:
/// x]` rendering does not match cargo's `name, alias` style;
/// `help_rendering::prepare_top_level_command` rebuilds the
/// subcommand rows and feeds them in via `after_help`.
const HELP_TEMPLATE: &str = concat!(
    "{about-with-newline}\n",
    "{usage-heading} {usage}\n",
    "\n",
    // Bold + bright green, like clap's auto `Usage:` style.
    "\x1b[1m\x1b[92mOptions:\x1b[0m\n",
    "{options}",
    "{after-help}",
);

/// clap value parser for `-Z`: exact-match against the typed
/// feature list, surfacing the enum's own error wording (which
/// names every recognized feature).
fn parse_experimental_feature(
    raw: &str,
) -> Result<cabin_core::ExperimentalFeature, cabin_core::UnknownExperimentalFeature> {
    raw.parse()
}

/// clap value parser for `-p` / `--exclude`: a workspace member is
/// named by its exact package name, so a value outside the package
/// grammar is refused up front with the grammar's own diagnostic.
pub(crate) fn parse_package_name(raw: &str) -> Result<String, cabin_core::ValidationError> {
    cabin_core::PackageName::new(raw).map(String::from)
}

// Use the same clap declarations for the public command tree and the
// parser. Completions and man pages need all subcommand arguments. For
// dispatch clap can add them when it builds the selected subcommand.
macro_rules! cli {
    ($cli:item enum Command { $($(#[$($attr:tt)*])* $name:ident($args:ty),)* }) => {
        $cli

        #[derive(Debug, Subcommand)]
        pub(crate) enum Command {
            $($(#[$($attr)*])* $name($args),)*
        }

        pub(crate) fn parsing_command() -> clap::Command {
            $cli

            #[derive(Debug, Subcommand)]
            enum Command {
                $(
                    $(#[$($attr)*])*
                    #[command(defer(add_arguments::<$args>))]
                    $name,
                )*
            }

            // The variant descriptions take precedence over the argument
            // struct's own documentation in the public tree.
            fn add_arguments<A: Args>(cmd: clap::Command) -> clap::Command {
                use clap::builder::{Resettable, StyledStr};

                let about = Resettable::<StyledStr>::from(cmd.get_about().cloned());
                let long_about = Resettable::<StyledStr>::from(cmd.get_long_about().cloned());
                A::augment_args(cmd).about(about).long_about(long_about)
            }

            <Cli as clap::CommandFactory>::command()
        }
    };
}

cli! {
/// Top-level Cabin CLI parser.
#[derive(Debug, Parser)]
#[command(
    name = "cabin",
    // Fixed, so usage lines read `cabin` rather than argv[0]'s file
    // name (`cabin.exe` on Windows), and match the help `cabin` alone
    // prints from a command built without argv.
    bin_name = "cabin",
    about = "A package manager and build system for C/C++",
    disable_version_flag = true,
    styles = cli_styles(),
    help_template = HELP_TEMPLATE,
    // Compact, cargo-style option rows: keep the description
    // inline with the flag name rather than dropping it to
    // its own line for every entry.
    next_line_help = false,
)]
pub struct Cli {
    /// Use verbose output (-vv very verbose output).
    //
    // `ArgAction::Count` collects repeated `-v` occurrences;
    // counts of two or more clamp to `Verbosity::VeryVerbose`.
    #[arg(
        short = 'v',
        long = "verbose",
        global = true,
        action = clap::ArgAction::Count,
        conflicts_with = "quiet",
        display_order = 1,
    )]
    pub(crate) verbose: u8,

    /// Do not print cabin log messages.
    #[arg(
        short = 'q',
        long = "quiet",
        global = true,
        conflicts_with = "verbose",
        display_order = 2
    )]
    pub(crate) quiet: bool,

    /// Coloring: auto, always, never [default: auto]
    //
    // Single-line rustdoc keeps `cabin --help` compact.  The
    // literal "[default: auto]" is part of the description
    // because clap does not render a `default_value` for
    // `Option<...>` enum flags.
    //
    // Precedence is `--color` > `CABIN_TERM_COLOR` >
    // `[term] color` config > `auto`; see
    // `docs/environment-variables.md` for the full table.
    #[arg(
        long,
        value_name = "WHEN",
        value_enum,
        global = true,
        hide_possible_values = true,
        display_order = 3
    )]
    pub(crate) color: Option<CliColorChoice>,

    /// List installed commands.
    //
    // The dispatcher short-circuits on this flag before
    // touching `cli.command`, so combining it with a
    // subcommand silently ignores the subcommand.  The flag
    // intentionally co-exists with global flags like
    // `--color` so `cabin --color always --list` renders the
    // listing with the requested color treatment.
    #[arg(long, display_order = 4)]
    pub(crate) list: bool,

    /// Enable an experimental feature (may be repeated).
    //
    // Mirrors cargo's `-Z`.  The recognized names live in
    // `cabin_core::ExperimentalFeature`; an unknown name is
    // rejected by the value parser with the full list, so
    // future features fall out of the enum rather than a
    // feature-specific arm here.
    #[arg(
        short = 'Z',
        value_name = "FEATURE",
        global = true,
        action = clap::ArgAction::Append,
        value_parser = parse_experimental_feature,
        display_order = 5,
    )]
    pub(crate) unstable: Vec<cabin_core::ExperimentalFeature>,

    /// Print version info without running a command.
    //
    // Replaces clap's auto `--version` so the flag can route
    // through `cabin version`'s dispatcher: `cabin --version`
    // prints the concise line and `cabin --version --verbose`
    // prints the same key/value block `cabin version -v`
    // emits.  Display order keeps the `-h, -V` pair adjacent.
    #[arg(
        short = 'V',
        long = "version",
        action = clap::ArgAction::SetTrue,
        display_order = 6,
    )]
    pub(crate) version: bool,

    // The subcommand is `Option<...>` so `cabin --list` and
    // `cabin --version` keep working without one.  The
    // dispatcher prints the curated help and exits cleanly when
    // both `--list` is unset and `command` is `None`.
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

// `cabin --help` is the curated, day-to-day surface and
// closely mirrors `cargo --help`.  Subcommands tagged
// `#[command(hide = true)]` below stay fully functional but
// surface only through `cabin --list`, `cabin <sub> --help`,
// shell completions, and per-subcommand man pages.
//
// Curation pattern (matching cargo --help):
// - hide inspection-only commands (`metadata`, `tree`,
//   `explain`) - useful for scripts / CI, rarely typed
//   day-to-day;
// - hide low-level / scripting commands (`resolve`) -
//   `cabin metadata` and `cabin update` are the user-facing
//   paths;
// - hide offline / networking helpers (`fetch`, `vendor`) -
//   triggered automatically when needed;
// - hide pre-publish packaging (`package`) - `publish` is
//   the user-facing entry;
// - hide distribution helpers (`compgen`, `mangen`) - aimed
//   at downstream packagers;
// - hide registry account and maintenance commands (`login`,
//   `logout`, `yank`), which `cargo --help` also omits.
//
// `version` stays visible because it is a direct user-facing
// command; `cabin --version` and `cabin version`
// agree on the concise wording.
// A subcommand's first doc paragraph is the summary `cabin
// --help` and `cabin --list` show; `cabin <sub> --help` shows
// the whole doc comment.
enum Command {
    /// Create a new cabin package in an existing directory.
    Init(InitArgs),
    /// Create a new cabin package.
    ///
    /// Scaffolds a new package at `<PATH>`.  The directory must
    /// not already exist.
    New(NewArgs),
    /// Add dependencies to a cabin.toml manifest file.
    ///
    /// Edits the manifest in place, preserving its existing
    /// formatting and comments.  Use `<scope>/<name>@<req>` to add a
    /// registry dependency, or `--path <dir>` to add a local package.
    Add(crate::cli::add::AddArgs),
    /// Remove a dependency from a cabin.toml manifest file.
    ///
    /// Deletes the named `[dependencies]` entries (`[dev-dependencies]`
    /// with `--dev`, `[build-dependencies]` with `--build`, those for some
    /// platforms with `--platform`), and the `[features]` entries and
    /// target `deps` that no longer work without them.  The rest of the
    /// manifest stays intact.
    Remove(crate::cli::remove::RemoveArgs),
    /// Show a package's version, license, libraries, and features.
    ///
    /// Looks for the package in the workspace, then for the version
    /// `cabin.lock` selects, then for the newest release in the
    /// registry.  Nothing but the registry's entry for the package is
    /// downloaded.
    Info(crate::cli::info::InfoArgs),
    /// Search the registry for packages.
    ///
    /// Lists the packages whose name or description contains the
    /// text, best match first, each as the line that `[dependencies]`
    /// takes.  A version that was just published or yanked may not show
    /// yet.
    Search(crate::cli::search::SearchArgs),
    /// Output workspace metadata as JSON.
    ///
    /// Prints the loaded workspace graph, selected build
    /// configuration view, and lockfile state (if any) in
    /// machine-readable form.  Use this for tooling / scripts;
    /// the human-facing inspection commands are `cabin tree`
    /// and `cabin explain`.
    #[command(hide = true)]
    Metadata(ManifestArgs),
    /// Compile a local package and all of its dependencies.
    ///
    /// Plans the build, writes `build.ninja` plus a
    /// Clang-compatible `compile_commands.json`, and invokes
    /// Ninja.
    //
    // `cabin b` parses as `cabin build`, and `cabin --help` /
    // `cabin --list` render the row as cargo's `build, b`.
    #[command(visible_alias = "b")]
    Build(BuildArgs),
    /// Check a local package for errors.
    ///
    /// Checks the selected packages' C, C++ and Objective-C sources in
    /// syntax-only mode (`-fsyntax-only`, or `/Zs` for MSVC) without assembling,
    /// archiving, or linking the selected targets. Compiles C++ module
    /// interfaces even in dependencies, and builds and runs any build
    /// scripts needed to prepare the sources.
    Check(BuildArgs),
    /// Remove build outputs.
    ///
    /// Deletes Cabin-generated build artifacts under the
    /// resolved `--build-dir`, or with `--gc` only those unused
    /// for a while.  Source files are never touched.
    Clean(CleanArgs),
    /// Run a binary or example of the local package.
    ///
    /// Builds the selected `executable` target, or the `example`
    /// that `--example` names, and executes it.  Arguments after
    /// `--` are forwarded verbatim to the executed program.
    #[command(visible_alias = "r")]
    Run(crate::cli::run::RunArgs),
    /// Install a package's executables, or its libraries.
    ///
    /// Builds the `executable` targets of a registry package, or of
    /// the package in `--path`, and copies them into the `bin`
    /// directory of the install root: `--root`, or `.cabin` in the
    /// home directory.  The directory is not added to `PATH`.  With
    /// `--lib`, the named libraries go into `lib` and their headers
    /// into `include`.
    Install(crate::cli::install::InstallArgs),
    /// Remove an installed package's files.
    ///
    /// Removes the files `cabin install` put into the install
    /// root for the package.  A file changed since then is left
    /// alone, and nothing is removed.
    Uninstall(crate::cli::install::UninstallArgs),
    /// Run the tests of a local package.
    ///
    /// Builds the selected packages' `test` targets and executes
    /// each one with a deterministic per-test `CABIN_*`
    /// environment overlay.  Arguments after `--` are forwarded
    /// verbatim to every test executable.
    #[command(visible_alias = "t")]
    Test(crate::cli::test::TestArgs),
    /// Resolve versioned dependencies.
    ///
    /// Resolves the manifest's versioned dependencies against
    /// a local JSON package index and prints the result.
    /// Most users prefer `cabin metadata` or `cabin update`.
    #[command(hide = true)]
    Resolve(ResolveArgs),
    /// Update dependencies as recorded in `cabin.lock`.
    Update(UpdateArgs),
    /// Fetch registry dependencies into the artifact cache.
    ///
    /// Fetches, verifies, and extracts the source archives of
    /// resolved registry dependencies.  Triggered
    /// automatically by `cabin build`, `cabin run`, and
    /// `cabin test`; use this command to warm the cache.
    #[command(hide = true)]
    Fetch(FetchArgs),
    /// Vendor external versioned dependencies locally.
    ///
    /// Materializes the selected external registry dependency
    /// closure into a deterministic local file-registry directory
    /// for offline use.  Local path dependencies stay local.
    /// Combine with `--offline --index-path <vendor-dir>` on
    /// subsequent commands.
    #[command(hide = true)]
    Vendor(crate::cli::vendor::VendorArgs),
    /// Display the dependency tree of the selected packages.
    ///
    /// Shows local dependencies and patches by default. Use
    /// `--resolved` to include cached registry packages. Both
    /// views leave out dev-dependencies.
    #[command(hide = true)]
    Tree(crate::cli::tree::TreeArgs),
    /// Explain a loaded package, target, source, or feature.
    ///
    /// Package, target, source, and feature subcommands map to
    /// the typed explanation model in `cabin-explain`.
    /// `build-config` reuses the same resolved configuration
    /// shape as `cabin metadata`.
    #[command(hide = true)]
    Explain(crate::cli::explain::ExplainArgs),
    /// Assemble the local package into a distributable archive.
    ///
    /// Builds a deterministic source archive plus canonical
    /// metadata for the package at `--manifest-path`.
    /// Typically driven by `cabin publish`.
    #[command(hide = true)]
    Package(PackageArgs),
    /// Publish a package to a registry.
    ///
    /// With `--registry-dir <PATH>`, writes the archive plus
    /// canonical metadata into a local Cabin file registry.  With
    /// `--dry-run` alone, stages the same artifacts under
    /// `--output-dir` without publishing them.  Behind
    /// `-Z remote-registry`, an HTTP index source (`--index-url` or
    /// the `[registry] index-url` config setting) uploads the same
    /// staged bytes to the registry's API origin.
    Publish(PublishArgs),
    /// Log in to a registry through GitHub.
    ///
    /// Resolves the registry from `--index-url` (or the
    /// `[registry] index-url` config setting, defaulting to Cabin's
    /// hosted registry), runs GitHub's device flow (a code to enter
    /// at github.com), and stores the minted short-lived session in
    /// the platform keychain (or the user-level `credentials.toml`
    /// when no keychain is available).
    #[command(hide = true)]
    Login(crate::cli::login::LoginArgs),
    /// Log out of a registry.
    ///
    /// The counterpart of `cabin login`: revokes the stored session
    /// on the registry (best-effort) and removes it from local
    /// storage.
    #[command(hide = true)]
    Logout(crate::cli::login::LogoutArgs),
    /// Yank or un-yank a published version on a remote registry.
    ///
    /// Requires `-Z remote-registry`.  A yank excludes the version
    /// from new resolution.  Existing pins still resolve.  Yanking
    /// alone does not block downloads.  `--undo` clears the flag.
    #[command(hide = true)]
    Yank(crate::cli::yank::YankArgs),
    /// Format codes using clang-format.
    ///
    /// Walks the selected packages' C/C++ sources and rewrites
    /// them in place using the user's `clang-format`.
    Fmt(crate::cli::fmt::FmtArgs),
    /// Run clang-tidy.
    ///
    /// Drives `run-clang-tidy` over the selected packages' C/C++
    /// sources using the generated `compile_commands.json`.
    Tidy(crate::cli::tidy::TidyArgs),
    /// Generate shell completion scripts for the `cabin` CLI.
    #[command(hide = true)]
    Compgen(CompgenArgs),
    /// Generate man pages for the `cabin` CLI.
    #[command(hide = true)]
    Mangen(MangenArgs),
    /// Show version information.
    ///
    /// Prints the same version as `cabin --version`, one line
    /// by default. Verbose output (`-v`, `--verbose`) adds
    /// stable `release` and `os` fields.
    Version(crate::cli::version::VersionArgs),
}
}

#[derive(Debug, Args)]
pub(crate) struct InitArgs {
    /// Package name.  Defaults to the current directory name.
    #[arg(long)]
    pub name: Option<String>,

    /// Use a binary (application) template [default].
    ///
    /// Conflicts with `--lib`.
    #[arg(short = 'b', long, group = "init_scaffold_kind")]
    pub bin: bool,

    /// Use a library template.
    ///
    /// Conflicts with `--bin`.
    #[arg(short = 'l', long, group = "init_scaffold_kind")]
    pub lib: bool,

    /// Write the template in C17. Conflicts with `--modules`.
    #[arg(long, conflicts_with = "modules")]
    pub c: bool,

    /// Write the template's code as a C++20 named module.
    #[arg(long)]
    pub modules: bool,
}

#[derive(Debug, Args)]
pub(crate) struct NewArgs {
    /// Path of the new package directory.  The directory must not already exist.
    #[arg(value_name = "PATH")]
    pub path: PathBuf,

    /// Package name.  Defaults to the final component of `<PATH>`.
    #[arg(long)]
    pub name: Option<String>,

    /// Use a binary (application) template [default].
    ///
    /// Conflicts with `--lib`.
    #[arg(short = 'b', long, group = "new_scaffold_kind")]
    pub bin: bool,

    /// Use a library template.
    ///
    /// Conflicts with `--bin`.
    #[arg(short = 'l', long, group = "new_scaffold_kind")]
    pub lib: bool,

    /// Write the template in C17. Conflicts with `--modules`.
    #[arg(long, conflicts_with = "modules")]
    pub c: bool,

    /// Write the template's code as a C++20 named module.
    #[arg(long)]
    pub modules: bool,
}

#[derive(Debug, Args)]
pub(crate) struct CleanArgs {
    /// Path to the cabin.toml manifest.  Same precedence rules
    /// as `cabin build`.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Build output directory.  Same precedence rules as
    /// `cabin build`: `--build-dir` > `CABIN_BUILD_DIR` >
    /// `[paths] build-dir` config setting > `build` in the
    /// workspace root.
    #[arg(long, value_name = "PATH")]
    pub build_dir: Option<PathBuf>,

    /// Compatibility alias for `--profile release`.  Cannot be
    /// used together with `--profile`.
    #[arg(short = 'r', long, conflicts_with = "profile")]
    pub release: bool,

    /// Limit the clean to the named build profile.  Without this
    /// flag every known profile sub-tree is in scope.
    #[arg(long, value_name = "NAME")]
    pub profile: Option<String>,

    /// Clean the outputs of `--target <TRIPLE>` builds, under
    /// `<build-dir>/.targets/<TRIPLE>/`, instead of the build machine's.
    #[arg(long, value_name = "TRIPLE", value_parser = cabin_core::TargetPlatform::from_triple)]
    pub target: Option<cabin_core::TargetPlatform>,

    /// Print the deletion plan without removing anything.  Output
    /// lists the paths that would be removed in deterministic
    /// order.
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// Remove only the build outputs Cabin's usage records show
    /// unused under the `[gc]` retention policy, in every profile
    /// and target.
    #[arg(long, conflicts_with_all = ["profile", "release", "target", "package", "workspace", "default_members", "exclude"])]
    pub gc: bool,

    /// With `--gc`: remove outputs unused for more than DAYS active
    /// days (days on which a build used this build directory).
    /// Overrides `gc.max-age`.
    #[arg(long, value_name = "DAYS", requires = "gc")]
    pub max_age: Option<std::num::NonZeroU32>,

    /// With `--gc`: then remove the least recently used outputs until
    /// the rest fit in SIZE (for example `10GiB`).  Overrides
    /// `gc.max-size`.
    #[arg(long, value_name = "SIZE", requires = "gc", value_parser = cabin_core::parse_byte_size)]
    pub max_size: Option<u64>,

    /// Workspace package-selection flags.
    #[command(flatten)]
    pub workspace_selection: WorkspaceSelectionArgs,
}

#[derive(Debug, Args)]
pub(crate) struct ManifestArgs {
    /// Path to the cabin.toml manifest.  May be a single-package manifest
    /// or a workspace root.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Feature selection flags.  Empty by default.
    #[command(flatten)]
    pub selection: ConfigSelectionArgs,

    /// Workspace package-selection flags.  The metadata view
    /// always reports every loaded package; selection flags choose
    /// the packages in `selected_packages`, from which feature
    /// resolution starts.
    #[command(flatten)]
    pub workspace_selection: WorkspaceSelectionArgs,

    /// Output format. `human` is a readable summary; `json`
    /// produces a machine-parseable document.  Defaults to `json`
    /// for back-compat with scripts that pipe the metadata output
    /// into `jq`.
    #[arg(long, value_name = "FORMAT", default_value = "json")]
    pub format: ResolveFormat,

    /// Profile to evaluate for the metadata view.  Defaults to the
    /// config `build.profile`, else `dev`.  The view always lists
    /// every available profile in the `profiles.available` array
    /// regardless of which one is selected.
    #[arg(long, value_name = "NAME")]
    pub profile: Option<String>,

    /// Toolchain-selection flags.  Same precedence rules as
    /// `cabin build` so the metadata view reflects exactly the
    /// toolchain a build would use.
    #[command(flatten)]
    pub toolchain: ToolchainSelectionArgs,

    /// Disable every active patch and source-replacement entry
    /// for this invocation.  Manifest `[patch]` tables and
    /// config `[patch]` / `[source-replacement]` declarations
    /// are ignored; ordinary `path = "..."` dependency edges
    /// and dependency declarations stay active.
    #[arg(long)]
    pub no_patches: bool,

    /// Forbid network access.  `cabin metadata` never uses the
    /// network, with or without this flag.
    #[arg(long)]
    pub offline: bool,
}

#[derive(Debug, Args)]
pub(crate) struct BuildArgs {
    /// Path to the cabin.toml manifest.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Directory for build outputs (build.ninja, object files, binaries).
    /// Precedence: `--build-dir` > `CABIN_BUILD_DIR` > `[paths]
    /// build-dir` config setting > `build` in the workspace root.
    #[arg(long, value_name = "PATH")]
    pub build_dir: Option<PathBuf>,

    /// Build with optimizations.
    ///
    /// Use release flags (-O3 -DNDEBUG) instead of debug flags
    /// (-g -O0).  Compatibility alias for `--profile release`;
    /// cannot be used together with `--profile`.
    #[arg(short = 'r', long, conflicts_with = "profile")]
    pub release: bool,

    /// Select the build profile (`dev`, `release`, or any custom
    /// profile declared in `[profile.<name>]`).  Defaults to the
    /// config `build.profile`, else `dev`.  Mutually exclusive with
    /// `--release`.
    #[arg(long, value_name = "NAME")]
    pub profile: Option<String>,

    /// Path to a directory containing the local JSON package index.
    /// Overrides the `[registry]` config setting and the default
    /// registry.  Mutually exclusive with `--index-url`.
    #[arg(long, value_name = "PATH")]
    pub index_path: Option<PathBuf>,

    /// Sparse HTTP index URL to read package metadata from.
    /// Mutually exclusive with `--index-path`.  Static sparse HTTP
    /// serving of the file-registry layout is supported
    /// (`<url>/config.json`, `<url>/packages/<scope>/<name>.json`;
    /// a bare local name reads `<url>/packages/<name>.json`).
    #[arg(long, value_name = "URL")]
    pub index_url: Option<String>,

    /// Override the default artifact cache directory.
    #[arg(long, value_name = "PATH")]
    pub cache_dir: Option<PathBuf>,

    #[arg(long, conflicts_with = "frozen", help = LOCKED_HELP)]
    pub locked: bool,

    #[arg(long, help = FROZEN_HELP)]
    pub frozen: bool,

    /// Forbid network access.  A URL index is read from the copy that
    /// earlier runs saved in the cache, and every archive has to be in
    /// the cache or in a local index.
    #[arg(long)]
    pub offline: bool,

    /// Enable named features.  May be passed multiple times; values
    /// may also be comma-separated (`--features simd,ssl`).  The
    /// selection applies to the root package being built.
    #[arg(short = 'F', long, value_name = "FEATURES")]
    pub features: Vec<String>,

    /// Enable every feature declared by the root package.  Combines
    /// with `--features` (the union is the same as `--all-features`)
    /// and overrides `--no-default-features`.
    #[arg(long)]
    pub all_features: bool,

    /// Disable the package's default features.  Without this flag, the
    /// names listed under `[features].default` are enabled.
    #[arg(long)]
    pub no_default_features: bool,

    /// Build only the named `library`, `shared-library`, `plugin`,
    /// or `header-only` target.
    /// `--lib`, `--bin`, `--test`, and `--example` may each be
    /// passed multiple times and combined, also with `--bins`,
    /// `--tests`, and `--examples`; without any of them or
    /// `--all-targets`, every library and executable of the
    /// selected packages is built.
    #[arg(long = "lib", value_name = "NAME")]
    pub lib: Vec<String>,

    /// Build only the named `executable` target.
    #[arg(long = "bin", value_name = "NAME")]
    pub bin: Vec<String>,

    /// Build only the named `test` target, with the selected
    /// packages' dev-dependencies active.
    #[arg(long = "test", value_name = "NAME")]
    pub test: Vec<String>,

    /// Build only the named `example` target, with the selected
    /// packages' dev-dependencies active.
    #[arg(long = "example", value_name = "NAME")]
    pub example: Vec<String>,

    /// Build every `executable` target of the selected packages.
    /// Targets whose `required-features` are off are skipped.
    #[arg(long)]
    pub bins: bool,

    /// Build every `test` target of the selected packages, with the
    /// packages' dev-dependencies active.  Targets whose
    /// `required-features` are off are skipped.
    #[arg(long)]
    pub tests: bool,

    /// Build every `example` target of the selected packages, with
    /// the packages' dev-dependencies active.  Targets whose
    /// `required-features` are off are skipped.
    #[arg(long)]
    pub examples: bool,

    /// Build every target of the selected packages, tests and
    /// examples included, with the packages' dev-dependencies
    /// active.  Targets whose `required-features` are off are
    /// skipped.  Takes precedence over the other flags that select
    /// targets.
    #[arg(long)]
    pub all_targets: bool,

    /// Workspace package-selection flags.
    #[command(flatten)]
    pub workspace_selection: WorkspaceSelectionArgs,

    /// Toolchain-selection flags.  Each flag (when supplied)
    /// overrides any `CC`/`CXX`/`AR` environment variable and
    /// any `[toolchain]` table in the workspace root manifest.
    #[command(flatten)]
    pub toolchain: ToolchainSelectionArgs,

    /// Disable every active patch and source-replacement entry
    /// for this invocation.  See `docs/patch-overrides.md`.
    #[arg(long)]
    pub no_patches: bool,

    /// Number of parallel jobs to use for building.
    ///
    /// Precedence: this flag > `CABIN_BUILD_JOBS` env var >
    /// `[build] jobs` config setting > backend default.  The
    /// value must be a positive integer; `0` is rejected.
    #[arg(short = 'j', long = "jobs", value_name = "N")]
    pub jobs: Option<cabin_core::BuildJobs>,
}

/// Toolchain-selection flag bundle shared by `cabin build`, `check`,
/// `run`, `test`, `metadata`, and `explain`.  Each flag accepts
/// either a bare command name (`clang++`, resolved against `PATH`)
/// or an explicit path (`/opt/llvm/bin/clang++`).
#[derive(Debug, Args, Default)]
pub(crate) struct ToolchainSelectionArgs {
    /// Override the C compiler.  Accepts a bare command name or a
    /// path.  Highest precedence - also overrides `CC` and
    /// `[toolchain].cc`.
    #[arg(long, value_name = "PATH-OR-NAME")]
    pub cc: Option<String>,

    /// Override the C++ compiler.  Accepts a bare command name or
    /// a path.  Highest precedence - also overrides `CXX` and
    /// `[toolchain].cxx`.
    #[arg(long, value_name = "PATH-OR-NAME")]
    pub cxx: Option<String>,

    /// Override the static-library archiver.  Accepts a bare
    /// command name or a path.  Highest precedence - also
    /// overrides `AR` and `[toolchain].ar`.
    #[arg(long, value_name = "PATH-OR-NAME")]
    pub ar: Option<String>,

    /// Select an executable that prefixes every C and C++ compile
    /// command. Accepts a command name or path; `none` disables it.
    /// Highest precedence - also overrides
    /// `CABIN_COMPILER_WRAPPER`, config `[build]`, and the manifest
    /// `[build] compiler-wrapper` declaration.
    /// Mutually exclusive with `--no-compiler-wrapper`.
    #[arg(long, value_name = "WRAPPER", conflicts_with = "no_compiler_wrapper")]
    pub compiler_wrapper: Option<String>,

    /// Disable the compiler wrapper for this invocation,
    /// regardless of any environment variable or manifest
    /// declaration.  Equivalent to `--compiler-wrapper none` but
    /// shorter to type.  Mutually exclusive with
    /// `--compiler-wrapper`.
    #[arg(long)]
    pub no_compiler_wrapper: bool,

    /// Compile without the targets' precompiled headers (`c-pch`,
    /// `cxx-pch`): each source compiles on its own includes, as it
    /// must be able to.  Applies to build dependencies too.
    #[arg(long)]
    pub no_pch: bool,

    /// Build for the platform named by a target triple such as
    /// `aarch64-unknown-linux-gnu` instead of the build machine.
    /// `cfg(...)` conditions evaluate for that platform, outputs go
    /// under `<build-dir>/.targets/<TRIPLE>/`, and Clang compilers receive
    /// `--target=<TRIPLE>`.  See `docs/toolchains.md`.
    #[arg(long, value_name = "TRIPLE", value_parser = cabin_core::TargetPlatform::from_triple)]
    pub target: Option<cabin_core::TargetPlatform>,

    /// Build against the headers and libraries under this directory:
    /// GCC and Clang receive `--sysroot=<DIR>`, or `-isysroot <DIR>`
    /// for an Apple target.  Overrides the config `[sysroot]` entry
    /// for `--target`.  See `docs/toolchains.md`.
    #[arg(long, value_name = "DIR")]
    pub sysroot: Option<PathBuf>,
}

impl ToolchainSelectionArgs {
    /// The platform this invocation builds for: the `--target` triple,
    /// or the build machine.
    pub(crate) fn platform(&self) -> cabin_core::TargetPlatform {
        self.target
            .clone()
            .unwrap_or_else(cabin_core::TargetPlatform::current)
    }
}

/// Feature selection shared by `metadata`, `tree`, `explain` and `fetch`.
#[derive(Debug, Args, Default)]
pub(crate) struct ConfigSelectionArgs {
    /// Enable named features.  May be repeated and/or comma-separated.
    #[arg(short = 'F', long, value_name = "FEATURES")]
    pub features: Vec<String>,

    /// Enable every declared feature.
    #[arg(long)]
    pub all_features: bool,

    /// Disable default features.
    #[arg(long)]
    pub no_default_features: bool,
}

/// Workspace selection flags for `cabin update`.
///
/// `cabin update` reserves `--package <name>` for its
/// "refresh this direct registry dep" semantic, so this
/// bundle deliberately omits `-p / --package`.  Members can still
/// be scoped by `--workspace`, `--default-members`, and
/// `--exclude`.  Adding a separate long flag (e.g.
/// `--scope-package`) for member-name selection is a deferred
/// improvement.
#[derive(Debug, Args, Default)]
pub(crate) struct WorkspaceSelectionArgsForUpdate {
    /// Operate on every workspace member, then apply `--exclude`.
    #[arg(long, conflicts_with = "default_members")]
    pub workspace: bool,

    /// Operate on `[workspace.default-members]`.  Errors when the
    /// Workspace declares no default-members.
    #[arg(long, conflicts_with = "workspace")]
    pub default_members: bool,

    /// Drop the named package from the selection.  Only valid in
    /// combination with `--workspace` or `--default-members`.
    #[arg(long, value_name = "PACKAGE", value_parser = parse_package_name)]
    pub exclude: Vec<String>,
}

/// Workspace package-selection flags shared across the commands
/// that operate on a (possibly multi-member) workspace.
///
/// Empty by default, in which case the documented default selection
/// applies: at the workspace root `[workspace.default-members]` if
/// declared, otherwise every member.  [`Invocation::scope`] narrows that
/// to one member for the commands that act on the current package.
#[derive(Debug, Args, Default)]
pub(crate) struct WorkspaceSelectionArgs {
    /// Operate on every workspace member, then apply `--exclude`.
    /// Mutually exclusive with `--package` / `--default-members`.
    #[arg(
        long,
        conflicts_with_all = &["package", "default_members"],
    )]
    pub workspace: bool,

    /// Operate on the named workspace package.  Repeat the flag to
    /// select multiple packages.  Errors when a name is not a workspace
    /// member or appears twice in the workspace.
    #[arg(long = "package", short = 'p', value_name = "PACKAGE", value_parser = parse_package_name)]
    pub package: Vec<String>,

    /// Operate on `[workspace.default-members]`.  Errors when the
    /// workspace declares no default-members.
    #[arg(long, conflicts_with_all = &["workspace", "package"])]
    pub default_members: bool,

    /// Drop the named package from the selection.  Only valid in
    /// combination with `--workspace` or `--default-members`.
    #[arg(long, value_name = "PACKAGE", value_parser = parse_package_name)]
    pub exclude: Vec<String>,
}

#[derive(Debug, Args)]
pub(crate) struct FetchArgs {
    /// Path to the cabin.toml manifest.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Path to a directory containing the local JSON package index.
    /// Overrides the `[registry]` config setting and the default
    /// registry.  Mutually exclusive with `--index-url`.
    #[arg(long, value_name = "PATH")]
    pub index_path: Option<PathBuf>,

    /// Sparse HTTP index URL to read package metadata from.
    /// Mutually exclusive with `--index-path`.
    #[arg(long, value_name = "URL")]
    pub index_url: Option<String>,

    /// Override the default artifact cache directory.
    #[arg(long, value_name = "PATH")]
    pub cache_dir: Option<PathBuf>,

    #[arg(long, conflicts_with = "frozen", help = LOCKED_HELP)]
    pub locked: bool,

    #[arg(long, help = FROZEN_HELP)]
    pub frozen: bool,

    /// Forbid network access.  A URL index is read from the copy that
    /// earlier runs saved in the cache, and every archive has to be in
    /// the cache or in a local index.
    #[arg(long)]
    pub offline: bool,

    /// Output format. `human` is a readable summary; `json` produces a
    /// machine-parseable document.  Defaults to `human`.
    #[arg(long, value_name = "FORMAT", default_value = "human")]
    pub format: ResolveFormat,

    /// Workspace package-selection flags.
    #[command(flatten)]
    pub workspace_selection: WorkspaceSelectionArgs,

    /// Include dev dependencies of the selected packages, as for `cabin test`.
    #[arg(long)]
    pub include_dev: bool,

    #[command(flatten)]
    pub selection: ConfigSelectionArgs,

    /// Disable every active patch and source-replacement entry
    /// for this invocation.  See `docs/patch-overrides.md`.
    #[arg(long)]
    pub no_patches: bool,
}

#[derive(Debug, Args)]
pub(crate) struct PackageArgs {
    /// Path to the cabin.toml manifest.  Must point at a single
    /// package; pure-workspace roots are rejected unless the
    /// Workspace selects exactly one member with `--package`.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Directory for the generated archive and metadata.  Defaults to
    /// `dist/`, which must not be a symlink.
    #[arg(long, value_name = "PATH")]
    pub output_dir: Option<PathBuf>,

    /// Output format. `human` is a readable summary; `json` produces
    /// a machine-parseable document.  Defaults to `human`.
    #[arg(long, value_name = "FORMAT", default_value = "human")]
    pub format: ResolveFormat,

    /// The package to package, by its exact name.  Defaults to that of
    /// `--manifest-path` or the current directory.  A workspace root may
    /// need the flag.
    #[arg(short = 'p', long, value_name = "PACKAGE", value_parser = parse_package_name)]
    pub package: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct PublishArgs {
    /// Path to the cabin.toml manifest.  Each must point at a single
    /// package, or at a workspace root with `--package`.  Repeat the
    /// flag to publish several packages in one invocation, in exactly
    /// the order given.  A remote batch stages and lint-checks everything
    /// before its first upload and authenticates once - which is what
    /// lets a trusted-publishing run exchange one OIDC token for its
    /// whole batch; the local `--registry-dir` flow writes each
    /// package in order.  Repeated paths are incompatible with
    /// `--package`.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Vec<PathBuf>,

    /// Read the manifest paths from this file, one a line, as if each
    /// were given with `--manifest-path` in that order: a batch no
    /// command line has room for.  Empty lines are ignored.
    #[arg(long, value_name = "PATH", conflicts_with = "manifest_path")]
    pub manifest_path_file: Option<PathBuf>,

    /// Directory for the dry-run's archive and metadata when
    /// `--registry-dir` is not given.  Defaults to `dist/`, which must
    /// not be a symlink.  Mutually exclusive with `--registry-dir`.
    #[arg(long, value_name = "PATH")]
    pub output_dir: Option<PathBuf>,

    /// Check the package without modifying a registry.  With
    /// `--registry-dir`, run the file registry's pre-write checks.
    /// Otherwise, stage the archive and metadata in `--output-dir`.
    /// The verification build may still fetch dependencies from
    /// the selected registry, including Cabin's default registry.
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// Local file-registry root to publish into.  Without
    /// `--dry-run`, the registry is mutated; with `--dry-run`, every
    /// pre-write check runs but the registry is left untouched.
    #[arg(long, value_name = "PATH")]
    pub registry_dir: Option<PathBuf>,

    /// Sparse HTTP index URL of the registry to publish to.  Falls
    /// back to the `[registry] index-url` config setting.  Requires
    /// `-Z remote-registry`; the staged archive and metadata are
    /// uploaded to the API origin the registry's `config.json`
    /// declares.  Combines with `--dry-run` (which writes nothing to
    /// the registry); `--output-dir` then names the staging directory.
    #[arg(long, value_name = "URL", conflicts_with = "registry_dir")]
    pub index_url: Option<String>,

    /// Publish changed bytes for an already-published version as a
    /// new packaging revision of that version.  Without this flag,
    /// republishing a version with different bytes fails - published
    /// revisions are immutable, and an accidental respin usually
    /// means a forgotten version bump.
    #[arg(long)]
    pub new_revision: bool,

    /// Publish only the versions the registry holds no revision of, and
    /// skip the rest: a batch rerun after an interruption or a lost
    /// response uploads what is missing and never revives a rejected
    /// version the registry holds or adds a packaging revision.  Bytes
    /// the registry already holds are the usual no-op.
    #[arg(long, conflicts_with_all = ["new_revision", "registry_dir"])]
    pub skip_existing: bool,

    /// Do not build the packaged archive before publishing it.  Every
    /// other publish requirement still applies.  A package that declares
    /// `[package.upstream]`, whose consumer tests are its verification,
    /// cannot skip it.
    #[arg(long)]
    pub no_verify: bool,

    /// Verify each package by running the consumer tests in this
    /// directory, relative to the directory of its manifest, instead of
    /// only building it.  A package that declares `[package.upstream]`
    /// is always verified this way, by default with its `tests`.
    #[arg(long, value_name = "PATH", conflicts_with = "no_verify")]
    pub consumer_tests: Option<PathBuf>,

    /// Kill a consumer test still running after this many seconds,
    /// which refuses the publish.
    #[arg(long, value_name = "SECONDS")]
    pub test_timeout: Option<std::num::NonZeroU64>,

    /// With `--dry-run`, write what was verified to this file, for an
    /// upload with `--verified` to check.
    #[arg(
        long,
        value_name = "PATH",
        requires = "dry_run",
        conflicts_with = "no_verify"
    )]
    pub record: Option<PathBuf>,

    /// With `--dry-run`, verify every package even after one fails,
    /// skipping those that depend on a package that was not verified,
    /// then list them all and fail.  Nothing is written, the
    /// `--record` file included, unless every package verified.
    #[arg(long, requires = "dry_run", conflicts_with_all = ["no_verify", "verified"])]
    pub keep_going: bool,

    /// With `--dry-run`, put the upstream archive of every port in the
    /// cache before any package is verified, so that one that cannot
    /// be had fails the run before the first build.  Every archive
    /// that failed is listed.
    #[arg(long, requires = "dry_run", conflicts_with_all = ["no_verify", "verified"])]
    pub fetch_first: bool,

    /// Upload without verifying, after checking that this record,
    /// written by `--dry-run --record` in the same GitHub Actions run,
    /// lists every package exactly as this invocation stages it.  A
    /// package that declares `[package.upstream]` is uploaded to a
    /// remote registry only this way.
    #[arg(
        long,
        value_name = "PATH",
        conflicts_with_all = ["dry_run", "registry_dir", "output_dir", "no_verify", "record"]
    )]
    pub verified: Option<PathBuf>,

    /// Wait out registry rate limits (`429`) instead of failing fast:
    /// retry after the advertised delay, a few attempts, capped.
    /// Multi-package batches always pace (a serial batch charges the
    /// publish bucket per attempt); this flag extends the same pacing
    /// to a single-package publish - automation reruns hit the same
    /// drained bucket, where an interactive publish wants the
    /// immediate error.
    #[arg(long)]
    pub retry_rate_limits: bool,

    /// Output format for the publish or dry-run report.
    #[arg(long, value_name = "FORMAT", default_value = "human")]
    pub format: ResolveFormat,

    /// The package to publish, by its exact name.  Defaults to that of
    /// `--manifest-path` or the current directory.  A workspace root may
    /// need the flag.
    #[arg(short = 'p', long, value_name = "PACKAGE", value_parser = parse_package_name)]
    pub package: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct ResolveArgs {
    /// Path to the cabin.toml manifest.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Path to a directory containing the local JSON package index.
    /// Overrides the `[registry]` config setting and the default
    /// registry.  Mutually exclusive with `--index-url`.
    #[arg(long, value_name = "PATH")]
    pub index_path: Option<PathBuf>,

    /// Sparse HTTP index URL to read package metadata from.
    /// Mutually exclusive with `--index-path`.
    #[arg(long, value_name = "URL")]
    pub index_url: Option<String>,

    /// Output format. `human` is a readable summary; `json` produces a
    /// machine-parseable document.  Defaults to `human`.
    #[arg(long, value_name = "FORMAT", default_value = "human")]
    pub format: ResolveFormat,

    /// Leave `cabin.lock` unchanged. When resolving registry dependencies,
    /// require it to match the lockfile this resolution would write.
    #[arg(long, conflicts_with = "frozen")]
    pub locked: bool,

    /// Like `--locked`, but resolve only from a local index or a saved
    /// copy of a URL index.
    #[arg(long)]
    pub frozen: bool,

    /// Forbid network access.  A URL index is read from the copy that
    /// earlier runs saved in the cache, and every archive has to be in
    /// the cache or in a local index.
    #[arg(long)]
    pub offline: bool,

    /// Workspace package-selection flags.  Only the registry
    /// dependencies of the selected packages' closure are resolved.
    #[command(flatten)]
    pub workspace_selection: WorkspaceSelectionArgs,

    /// Feature names to enable on selected root packages.
    /// Repeatable; values may also be comma-separated.
    #[arg(short = 'F', long, value_name = "FEATURES")]
    pub features: Vec<String>,

    /// Enable every declared feature on selected root packages.
    /// Combines with `--features` (the union is requested).
    #[arg(long)]
    pub all_features: bool,

    /// Disable selected root packages' `default` feature.
    #[arg(long)]
    pub no_default_features: bool,

    /// Disable every active patch and source-replacement entry
    /// for this invocation.  See `docs/patch-overrides.md`.
    #[arg(long)]
    pub no_patches: bool,
}

#[derive(Debug, Args)]
pub(crate) struct UpdateArgs {
    /// Path to the cabin.toml manifest.
    #[arg(short = 'm', long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,

    /// Path to a directory containing the local JSON package index.
    /// Overrides the `[registry]` config setting and the default
    /// registry.  Mutually exclusive with `--index-url`.
    #[arg(long, value_name = "PATH")]
    pub index_path: Option<PathBuf>,

    /// Sparse HTTP index URL to read package metadata from.
    /// Mutually exclusive with `--index-path`.
    #[arg(long, value_name = "URL")]
    pub index_url: Option<String>,

    /// Update only the named **dependency** (and any of its
    /// transitive deps that must change to satisfy the new
    /// constraints).  Without this flag every dependency that
    /// the run selects is resolved again.
    ///
    /// `--package` here means "refresh this direct versioned
    /// dependency", *not* "scope to this workspace member".
    /// Workspace members can still be scoped through
    /// `--workspace`, `--default-members`, and `--exclude`; the
    /// workspace-selection bundle on `cabin update` deliberately
    /// omits `-p` / `--package` to avoid the name collision.
    #[arg(long, value_name = "NAME")]
    pub package: Option<String>,

    /// Output format for the resulting resolution.
    #[arg(long, value_name = "FORMAT", default_value = "human")]
    pub format: ResolveFormat,

    /// Forbid network access.  A URL index is read from the copy that
    /// earlier runs saved in the cache, and every archive has to be in
    /// the cache or in a local index.
    #[arg(long)]
    pub offline: bool,

    /// Workspace package-selection flags scoped to
    /// `cabin update`'s flag space (no `-p / --package`; see the
    /// docstring on `package` above).
    #[command(flatten)]
    pub workspace_selection: WorkspaceSelectionArgsForUpdate,

    /// Disable every active patch and source-replacement entry
    /// for this invocation.  See `docs/patch-overrides.md`.
    #[arg(long)]
    pub no_patches: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum ResolveFormat {
    Human,
    Json,
}

/// Default manifest filename used by every command.
const MANIFEST_FILENAME: &str = scaffold::MANIFEST_FILENAME;

/// Dispatch a parsed CLI invocation.  Returns the exit code the
/// process should propagate: `cabin run` forwards the spawned
/// program's exit status, `cabin fmt` / `cabin tidy` return
/// `ExitCode::FAILURE` for a failed `--check` or clang-tidy run, and
/// every other command returns `ExitCode::SUCCESS` or an error.
///
/// `color` is the [`cabin_core::ColorChoice`] [`crate::run`]
/// resolved from `cli.color`, the env, and the user-level config;
/// a command that styles its output takes it as an explicit
/// argument rather than re-deriving it.
pub(crate) fn run(
    cli: Cli,
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<std::process::ExitCode> {
    use std::process::ExitCode;
    if cli.version {
        crate::cli::version::version(crate::cli::version::VersionArgs {}, reporter.verbosity())?;
        return Ok(ExitCode::SUCCESS);
    }
    // `--list` wins over any subcommand, which it ignores (see
    // `Cli::list`), and prints in the resolved `color`.
    if cli.list {
        let mut stdout = crate::term_setup::stdout_stream(color);
        crate::command_list::print_list(&mut stdout)?;
        return Ok(ExitCode::SUCCESS);
    }
    let Some(command) = cli.command else {
        // `cabin` with no subcommand prints the curated help
        // and exits zero, matching the prior implicit behavior
        // (clap's auto help) but routed through the dispatcher
        // so the exit code is documented here.
        crate::help_rendering::prepare_top_level_command(&[])
            .color(crate::term_setup::clap_color(color))
            .print_help()
            .context("failed to print top-level help")?;
        // Cargo prints help and exits 0 when invoked with no
        // arguments.  Cabin matches that.
        return Ok(ExitCode::SUCCESS);
    };
    // The parsed `-Z` occurrences travel as one typed
    // `ExperimentalFeatures` set so the gated commands can ask
    // "is remote-registry enabled" without re-parsing argv.  Only
    // the mutation surfaces (publish / yank) consume it today.
    let experimental_features: cabin_core::ExperimentalFeatures =
        cli.unstable.iter().copied().collect();
    match command {
        Command::Init(args) => init(&args, reporter).map(|()| ExitCode::SUCCESS),
        Command::New(args) => new(&args, reporter).map(|()| ExitCode::SUCCESS),
        Command::Add(args) => crate::cli::add::add(&args, reporter).map(|()| ExitCode::SUCCESS),
        Command::Remove(args) => {
            crate::cli::remove::remove(&args, reporter).map(|()| ExitCode::SUCCESS)
        }
        Command::Info(args) => crate::cli::info::info(&args, reporter).map(|()| ExitCode::SUCCESS),
        Command::Metadata(args) => {
            crate::cli::metadata::metadata(&args, reporter).map(|()| ExitCode::SUCCESS)
        }
        Command::Build(args) => {
            build(&args, reporter, BuildMode::Build, color).map(|()| ExitCode::SUCCESS)
        }
        Command::Check(args) => {
            build(&args, reporter, BuildMode::Check, color).map(|()| ExitCode::SUCCESS)
        }
        Command::Clean(args) => clean(&args, reporter).map(|()| ExitCode::SUCCESS),
        Command::Run(args) => crate::cli::run::run(&args, reporter, color),
        Command::Install(args) => {
            crate::cli::install::install(&args, reporter, color).map(|()| ExitCode::SUCCESS)
        }
        Command::Uninstall(args) => {
            crate::cli::install::uninstall(&args, reporter).map(|()| ExitCode::SUCCESS)
        }
        Command::Test(args) => {
            crate::cli::test::test(&args, reporter, color).map(|()| ExitCode::SUCCESS)
        }
        Command::Resolve(args) => resolve(&args, reporter).map(|()| ExitCode::SUCCESS),
        Command::Update(args) => update(&args, reporter).map(|()| ExitCode::SUCCESS),
        Command::Fetch(args) => fetch(&args, reporter).map(|()| ExitCode::SUCCESS),
        Command::Search(args) => {
            crate::cli::search::search(&args, reporter).map(|()| ExitCode::SUCCESS)
        }
        Command::Vendor(args) => {
            crate::cli::vendor::vendor(&args, reporter).map(|()| ExitCode::SUCCESS)
        }
        Command::Tree(args) => crate::cli::tree::tree(&args, reporter).map(|()| ExitCode::SUCCESS),
        Command::Explain(args) => {
            crate::cli::explain::explain(&args, reporter).map(|()| ExitCode::SUCCESS)
        }
        Command::Package(args) => package(&args, reporter).map(|()| ExitCode::SUCCESS),
        Command::Publish(args) => {
            publish(&args, reporter, &experimental_features, color).map(|()| ExitCode::SUCCESS)
        }
        Command::Login(args) => {
            crate::cli::login::login(&args, reporter).map(|()| ExitCode::SUCCESS)
        }
        Command::Logout(args) => {
            crate::cli::login::logout(&args, reporter).map(|()| ExitCode::SUCCESS)
        }
        Command::Yank(args) => crate::cli::yank::yank(&args, reporter, &experimental_features)
            .map(|()| ExitCode::SUCCESS),
        Command::Fmt(args) => crate::cli::fmt::fmt(&args, reporter),
        Command::Tidy(args) => crate::cli::tidy::tidy(&args, reporter),
        Command::Compgen(args) => crate::completions::run(&args).map(|()| ExitCode::SUCCESS),
        Command::Mangen(args) => crate::manpages::run(&args).map(|()| ExitCode::SUCCESS),
        Command::Version(args) => {
            crate::cli::version::version(args, reporter.verbosity()).map(|()| ExitCode::SUCCESS)
        }
    }
}

/// `value` for a lookup of the names in it, whose error can show a part of a
/// URL, which by itself is none.  A name has no `@`, so no valid value changes.
///
/// Outside Verus: `str::contains` has no specification.
/// `a_feature_name_is_never_changed` covers it.
pub(crate) fn names_without_credentials(value: &str) -> Cow<'_, str> {
    if value.contains('@') {
        cabin_core::hide_credentials_in_value(value).into()
    } else {
        value.into()
    }
}

/// Convert raw `--features` flag values into a `SelectionRequest`.
/// Validation against package declarations happens later, in feature
/// resolution and `BuildConfiguration::resolve`.
pub(crate) fn build_selection_request(
    feature_args: &[String],
    all_features: bool,
    no_default_features: bool,
) -> cabin_core::SelectionRequest {
    let mut features: BTreeSet<String> = BTreeSet::new();
    for raw in feature_args {
        for token in names_without_credentials(raw).split(',') {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                continue;
            }
            features.insert(trimmed.to_owned());
        }
    }
    cabin_core::SelectionRequest {
        features,
        all_features,
        no_default_features,
    }
}

/// What an invocation is about.
pub(crate) struct Invocation {
    /// The manifest to load: the workspace root's, or that of a package
    /// outside any workspace.
    pub manifest_path: PathBuf,
    /// The manifest of the workspace member the invocation is inside,
    /// or that `--manifest-path` names.
    pub member: Option<PathBuf>,
}

impl Invocation {
    /// The manifest of the package the invocation is about.
    pub(crate) fn current_manifest(&self) -> &Path {
        self.member.as_deref().unwrap_or(&self.manifest_path)
    }

    /// `selection` for a command that acts on the current package.
    ///
    /// The choice is [`cabin_workspace::PackageSelection::inside_member`]'s.
    /// It assumes that the member's manifest still gives the name under
    /// which the workspace loads it, which
    /// `a_command_inside_a_member_acts_on_that_member` covers.
    pub(crate) fn scope(
        &self,
        selection: cabin_workspace::PackageSelection,
    ) -> Result<cabin_workspace::PackageSelection> {
        Ok(match self.member_name()? {
            Some(name) => selection.inside_member(name),
            None => selection,
        })
    }

    /// The name of the package in [`Self::member`].
    fn member_name(&self) -> Result<Option<String>> {
        let Some(member) = &self.member else {
            return Ok(None);
        };
        let package = cabin_manifest::load_manifest(member)?.package;
        Ok(package.map(|package| package.name.as_str().to_owned()))
    }
}

/// Resolve what the user is operating on: the workspace root above the
/// current directory, or above the package whose manifest
/// `--manifest-path` names, and else that package alone.
///
/// When discovery refuses the root above a named manifest, the package
/// is loaded without a workspace, so that a manifest planted in a shared
/// directory cannot take away the way past it.
///
/// The choice rests on [`cabin_workspace::discover_manifest`], which
/// Verus has no model of.  `a_command_inside_a_member_acts_on_that_member`
/// and the tests after it cover each outcome.
pub(crate) fn resolve_invocation(args_path: Option<&Path>) -> Result<Invocation> {
    let cwd = std::env::current_dir().context("failed to determine current directory")?;
    let Some(path) = args_path else {
        return Ok(match cabin_workspace::discover_manifest(&cwd)? {
            Some(found) => Invocation {
                manifest_path: found.manifest_path,
                member: found.member,
            },
            None => Invocation {
                manifest_path: cwd.join(MANIFEST_FILENAME),
                member: None,
            },
        });
    };
    let path = cwd.join(path);
    // Canonical, so the walk visits the directory's real ancestors.
    if path.ends_with(MANIFEST_FILENAME)
        && let Some(dir) = path.parent()
        && let Ok(dir) = cabin_fs::canonicalize(dir)
    {
        use cabin_workspace::WorkspaceError::{
            NestedWorkspaceDiscovery, UnclaimedPackage, UntrustedWorkspaceRoot,
        };
        match cabin_workspace::discover_manifest(&dir) {
            Ok(Some(found))
                if found.member.as_deref().and_then(Path::parent) == Some(dir.as_path()) =>
            {
                return Ok(Invocation {
                    manifest_path: found.manifest_path,
                    member: found.member,
                });
            }
            Ok(_)
            | Err(
                NestedWorkspaceDiscovery { .. }
                | UnclaimedPackage { .. }
                | UntrustedWorkspaceRoot { .. },
            ) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Invocation {
        manifest_path: path,
        member: None,
    })
}

/// The manifest to load, for a command that acts on the whole workspace
/// unless a flag picks packages.
pub(crate) fn resolve_invocation_manifest(args_path: Option<&Path>) -> Result<PathBuf> {
    Ok(resolve_invocation(args_path)?.manifest_path)
}

/// Translate the `--workspace` / `--package` / `--default-members`
/// flags into a [`cabin_workspace::PackageSelection`] that excludes no
/// package.  (The `--exclude` of `cabin fmt` and `cabin tidy` names
/// paths, which source discovery handles.)
///
/// Outside Verus: `to_vec` of strings has no specification.
/// `update_locks_the_dependencies_of_the_selected_members` and
/// `unselected_package_between_two_selected_ones_is_not_walked` cover it.
pub(crate) fn package_selection_from_flags(
    workspace: bool,
    packages: &[String],
    default_members: bool,
) -> cabin_workspace::PackageSelection {
    use cabin_workspace::SelectionMode;
    let mode = if workspace {
        SelectionMode::WholeWorkspace
    } else if !packages.is_empty() {
        SelectionMode::ExplicitPackages(packages.to_vec())
    } else if default_members {
        SelectionMode::DefaultMembers
    } else {
        SelectionMode::CurrentPackage
    };
    cabin_workspace::PackageSelection {
        mode,
        exclude: Vec::new(),
    }
}

/// Convert CLI workspace-selection flags into a
/// `cabin_workspace::PackageSelection`.
pub(crate) fn build_workspace_selection(
    args: &WorkspaceSelectionArgs,
) -> cabin_workspace::PackageSelection {
    cabin_workspace::PackageSelection {
        exclude: args.exclude.clone(),
        ..package_selection_from_flags(args.workspace, &args.package, args.default_members)
    }
}

/// Resolve features for the selected closure.  Roots receive the
/// caller-provided request; non-root reachable packages inherit
/// requests through dependency edges per the documented feature
/// model.  The returned [`cabin_feature::FeatureResolution`] is
/// then threaded into the dependency-iteration helpers so
/// disabled optional dependencies disappear from the resolver /
/// fetch / build planning.  `platform` is the build's platform;
/// dependency resolution passes `None` to admit every platform's
/// declarations.
pub(crate) fn compute_feature_resolution(
    graph: &PackageGraph,
    selection: &cabin_workspace::ResolvedSelection,
    request: &cabin_core::SelectionRequest,
    platform: Option<&cabin_core::TargetPlatform>,
    dev_for: &BTreeSet<String>,
) -> Result<cabin_feature::FeatureResolution> {
    let root_request: cabin_feature::RootFeatureRequest = request.into();
    cabin_feature::resolve_features(graph, &selection.packages, &root_request, platform, dev_for)
        .map_err(anyhow::Error::from)
}

/// The features that the inspection commands report: those of the selected
/// packages on `platform`, without dev-dependencies, and those of the build
/// context they reach.  Fails when a normal or build requirement of a local
/// package of either, optional ones aside, rules out the version of a patch.
pub(crate) fn inspection_features(
    graph: &PackageGraph,
    selection: &cabin_workspace::ResolvedSelection,
    request: &cabin_core::SelectionRequest,
    platform: &cabin_core::TargetPlatform,
    patches: &cabin_workspace::ActivePatchSet,
) -> Result<(
    cabin_feature::FeatureResolution,
    cabin_feature::FeatureResolution,
)> {
    let features =
        compute_feature_resolution(graph, selection, request, Some(platform), &BTreeSet::new())?;
    let build_features = cabin_feature::resolve_build_context_features(
        graph,
        &features,
        Some(platform),
        Some(&cabin_core::TargetPlatform::current()),
    )?;
    patch::validate_patch_versions(
        graph,
        patches,
        features.included.union(&build_features.included),
    )?;
    Ok((features, build_features))
}

/// The packages `features` includes plus the build context its
/// build edges reach.
pub(crate) fn included_in_either_context(
    graph: &PackageGraph,
    features: &cabin_feature::FeatureResolution,
    platform: &cabin_core::TargetPlatform,
) -> Result<BTreeSet<usize>> {
    let build = cabin_feature::resolve_build_context_features(
        graph,
        features,
        Some(platform),
        Some(&cabin_core::TargetPlatform::current()),
    )?;
    Ok(features.included.union(&build.included).copied().collect())
}

/// Flatten a [`cabin_feature::FeatureResolution`] into the
/// per-package enabled-feature map the build planner consumes for
/// `required-features` gating ([`cabin_build::PlanRequest`]'s
/// `enabled_features`).
pub(crate) fn enabled_features_by_package(
    resolution: &cabin_feature::FeatureResolution,
) -> std::collections::HashMap<usize, BTreeSet<String>> {
    resolution
        .per_package
        .iter()
        .map(|(idx, resolved)| (*idx, resolved.enabled_features.clone()))
        .collect()
}

/// The per-package enabled optional dependencies of `resolution`, the
/// planner's [`cabin_build::PlanRequest`] `enabled_optional_deps`.
pub(crate) fn enabled_optional_deps_by_package(
    resolution: &cabin_feature::FeatureResolution,
) -> std::collections::HashMap<usize, BTreeSet<String>> {
    resolution
        .per_package
        .iter()
        .map(|(idx, resolved)| (*idx, resolved.enabled_optional_deps.clone()))
        .collect()
}

/// Result of [`select_single_package_manifest`].  Carries both the
/// manifest path and the pre-resolved `Package`, so member manifests
/// with `dep = { workspace = true }` reach `cabin-package` after the
/// workspace loader has substituted the inherited requirement.
struct SinglePackage {
    manifest_path: PathBuf,
    /// The manifest whose `.cabin/config.toml` applies: the workspace
    /// root's, or the package's own outside a workspace.
    root_manifest: PathBuf,
    /// `None` for a standalone manifest path: `cabin-package`'s own
    /// validator decides what to do with any unresolved workspace
    /// dep it sees.  For a workspace member, `cabin-workspace` has
    /// already resolved any `workspace = true` deps.
    resolved_project: Option<cabin_core::Package>,
    /// The workspace root's `[workspace.dependencies]` (empty for a
    /// standalone manifest), so archive staging can rewrite
    /// dependency `{ workspace = true }` markers to the author's
    /// original requirement spelling.
    workspace_dependencies: cabin_core::WorkspaceDependencies,
}

/// Pick the single package manifest path that `cabin add` /
/// `remove` / `package` / `publish` should operate on.  In a
/// workspace that is the one `--package <name>` selects, or the
/// member the invocation is inside, which at the workspace root is the
/// root's own package unless `default-members` is declared; without one
/// the flag is required.  Outside a workspace the invocation manifest is
/// the package, and `--package` may name it.
fn select_single_package_manifest(
    invocation: &Invocation,
    package: Option<&str>,
    command: &'static str,
) -> Result<SinglePackage> {
    let manifest_path = &invocation.manifest_path;
    let parsed = cabin_manifest::load_manifest(manifest_path)
        .with_context(|| format!("failed to load manifest at {}", manifest_path.display()))?;
    let name = match cabin_workspace::OnePackage::choose(
        parsed.workspace.is_some(),
        package.map(str::to_owned),
        parsed.package.as_ref().map(|own| own.name.as_str()),
        invocation.member_name()?,
    ) {
        cabin_workspace::OnePackage::Named(name) => name,
        cabin_workspace::OnePackage::Standalone => {
            return Ok(SinglePackage {
                manifest_path: manifest_path.clone(),
                root_manifest: manifest_path.clone(),
                resolved_project: None,
                workspace_dependencies: cabin_core::WorkspaceDependencies::new(),
            });
        }
        cabin_workspace::OnePackage::Unclear => {
            bail!("`cabin {command}` acts on one package; name it with `--package <name>`")
        }
    };
    let graph = cabin_workspace::load_workspace(manifest_path)?;
    let selection = cabin_workspace::PackageSelection {
        mode: cabin_workspace::SelectionMode::ExplicitPackages(vec![name]),
        exclude: Vec::new(),
    };
    let selected = cabin_workspace::resolve_package_selection(&graph, &selection)?.packages[0];
    Ok(SinglePackage {
        manifest_path: graph.packages[selected].manifest_path.clone(),
        root_manifest: manifest_path.clone(),
        resolved_project: Some(graph.packages[selected].package.clone()),
        workspace_dependencies: parsed
            .workspace
            .map_or_default(|workspace| workspace.dependencies),
    })
}

/// Resolve the user-global cache directory, the fallback once
/// [`config::resolve_cache_dir`]'s `--cache-dir` ▶
/// `$CABIN_CACHE_DIR` ▶ `[paths] cache-dir` layers are all unset.
///
/// Precedence: `$CABIN_CACHE_HOME` ▶ the platform base cache
/// directory with a `cabin` suffix (`$XDG_CACHE_HOME/cabin` /
/// `~/.cache/cabin` on Linux and macOS, `%LOCALAPPDATA%\cabin` on
/// Windows).  The fallback shape mirrors `cabin_config::discovery`
/// so the cache home and config home follow the same rule.
///
/// The cache is content-addressed (registry archives land at
/// `<cache>/archives/sha256/<hex>.zip`), so the user-global default
/// lets two projects on the same machine share a single download.
pub(crate) fn user_cache_dir() -> Result<PathBuf> {
    use etcetera::{BaseStrategy, choose_base_strategy};
    let user_cache_home = choose_base_strategy()
        .ok()
        .map(|dirs| dirs.cache_dir().join("cabin"));
    user_cache_dir_with_env(&|key| std::env::var_os(key), user_cache_home.as_deref())
}

/// Inner form of [`user_cache_dir`] with the env lookup and the
/// platform user cache home injected so tests can drive the
/// precedence chain without touching real process env.  The
/// `CABIN_CACHE_HOME` override is Cabin-specific and resolves
/// directly to its value with no extra `cabin` component.
fn user_cache_dir_with_env(
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    xdg_cache_home: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(d) = env(cabin_env::CABIN_CACHE_HOME).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(d));
    }
    xdg_cache_home.map(Path::to_path_buf).ok_or_else(|| {
        anyhow::anyhow!(
            "no cache directory: set --cache-dir, CABIN_CACHE_DIR, CABIN_CACHE_HOME, XDG_CACHE_HOME, or HOME"
        )
    })
}

/// Resolve a path to an absolute one without requiring it to exist.
pub(crate) fn absolutise(path: &Path) -> std::io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_feature_name_is_never_changed() {
        // It looks like a registry token.
        let name = "cabin_tp_enable_the_experimental_backend_tests";
        assert_eq!(names_without_credentials(name), name);
        assert_eq!(
            names_without_credentials("https://u:a,b@h"),
            "https://*****@h"
        );
        assert_eq!(
            add::split_features(&[name.to_owned(), "x https://u:a b@h".to_owned()]),
            [name, "x", "https://*****@h"]
        );
    }

    #[test]
    fn rendered_templates_round_trip_through_parser() {
        use scaffold::ScaffoldKind::{Binary, Library};
        for (kind, modules) in [
            (Binary, false),
            (Binary, true),
            (Library, false),
            (Library, true),
        ] {
            let manifest = scaffold::render_manifest("hello", kind, modules);
            let parsed = cabin_manifest::parse_manifest_str(&manifest).unwrap();
            let package = parsed.package.expect("template should parse as a package");
            assert_eq!(package.name.as_str(), "hello");
            assert_eq!(package.targets.len(), 1);
            assert_eq!(package.targets[0].name.as_str(), "hello");
        }
    }

    #[test]
    fn subcommand_help_matches_the_full_tree() {
        use clap::CommandFactory;

        let full = Cli::command();
        for sub in full.get_subcommands() {
            let name = sub.get_name();
            for flag in ["-h", "--help"] {
                let help = |cmd: clap::Command| {
                    let err = cmd.try_get_matches_from(["cabin", name, flag]).unwrap_err();
                    assert_eq!(err.kind(), clap::error::ErrorKind::DisplayHelp);
                    err.to_string()
                };
                assert_eq!(help(parsing_command()), help(full.clone()), "{name} {flag}");
            }
        }
    }

    #[test]
    fn flags_shared_with_cargo_have_its_short_forms() {
        use clap::CommandFactory;

        let mut found = BTreeSet::new();
        for command in Cli::command().get_subcommands() {
            for arg in command.get_arguments() {
                let short = match arg.get_long() {
                    Some("dry-run") => 'n',
                    Some("features") => 'F',
                    Some("force") => 'f',
                    Some("manifest-path") => 'm',
                    Some("release") => 'r',
                    Some("sync") => 's',
                    _ => continue,
                };
                let (command, arg_name) = (command.get_name(), arg.get_id());
                assert_eq!(arg.get_short(), Some(short), "{command} {arg_name}");
                found.insert(short);
            }
        }
        assert_eq!(found.len(), 6);
    }

    // -------------------------------------------------------------
    // user_cache_dir precedence (XDG user-global default)
    // -------------------------------------------------------------

    type EnvFn = Box<dyn Fn(&str) -> Option<std::ffi::OsString>>;

    /// Build an env-lookup closure backed by a fixed map.  Mirrors
    /// the `env_with` helper in `cabin-config::discovery::tests`
    /// so the cache-dir tests look like the sibling config-dir
    /// tests they parallel.
    fn env_with(items: &[(&'static str, &str)]) -> EnvFn {
        let map: std::collections::HashMap<&'static str, std::ffi::OsString> = items
            .iter()
            .map(|(k, v)| (*k, std::ffi::OsString::from(*v)))
            .collect();
        Box::new(move |k| map.get(k).cloned())
    }

    /// The user cache home (`<HOME>/.cache/cabin`) Cabin resolves on
    /// Linux when `HOME` is `home` and `XDG_CACHE_HOME` is unset.
    /// Tests inject this so they exercise the fallback chain without
    /// mutating the process environment.
    fn home_xdg_cache_home(home: &str) -> PathBuf {
        PathBuf::from(home).join(".cache").join("cabin")
    }

    #[test]
    fn cabin_cache_home_used_when_cabin_cache_dir_unset() {
        // CABIN_CACHE_HOME is a Cabin-specific override: it
        // resolves directly to its value with no `cabin`
        // segment appended, and it wins over the xdg-resolved
        // path.
        let env = env_with(&[("CABIN_CACHE_HOME", "/tmp/cabin-home")]);
        let xdg = PathBuf::from("/tmp/xdg/cabin");
        let out = user_cache_dir_with_env(&env, Some(&xdg)).unwrap();
        assert_eq!(out, PathBuf::from("/tmp/cabin-home"));
    }

    #[test]
    fn xdg_cache_home_appends_cabin_segment() {
        // The injected `xdg_cache_home` represents the resolved user
        // cache home: the `cabin` segment is already applied, so
        // Cabin uses it verbatim.
        let env = env_with(&[]);
        let xdg = PathBuf::from("/tmp/xdg/cabin");
        let out = user_cache_dir_with_env(&env, Some(&xdg)).unwrap();
        assert_eq!(out, PathBuf::from("/tmp/xdg/cabin"));
    }

    #[test]
    fn home_cache_fallback_used_when_xdg_unset() {
        // When `XDG_CACHE_HOME` is unset, `xdg` falls back to
        // `$HOME/.cache`; the injected path simulates that.
        let env = env_with(&[]);
        let xdg = home_xdg_cache_home("/tmp/home");
        let out = user_cache_dir_with_env(&env, Some(&xdg)).unwrap();
        assert_eq!(out, PathBuf::from("/tmp/home/.cache/cabin"));
    }

    #[test]
    fn empty_cabin_cache_home_value_falls_through_to_xdg() {
        // Empty-as-unset rule for CABIN_CACHE_HOME so a shell that
        // exports the variable as empty doesn't short-circuit the
        // XDG fallback.
        let env = env_with(&[("CABIN_CACHE_HOME", "")]);
        let xdg = PathBuf::from("/tmp/xdg/cabin");
        let out = user_cache_dir_with_env(&env, Some(&xdg)).unwrap();
        assert_eq!(out, PathBuf::from("/tmp/xdg/cabin"));
    }

    #[test]
    fn all_envs_unset_returns_error() {
        // No CABIN_CACHE_HOME and no xdg-resolved path (e.g. HOME
        // and XDG_CACHE_HOME both unset on the host).
        let env = env_with(&[]);
        let err = user_cache_dir_with_env(&env, None).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("no cache directory"),
            "expected diagnostic mentioning 'no cache directory', got: {msg}"
        );
    }
}
