//! Resolve a [`cabin_core::ResolvedToolchain`] from layered
//! inputs.
//!
//! Precedence, applied per [`cabin_core::ToolKind`]:
//!
//! 1. CLI flag (`--cc`, `--cxx`, `--ar`).
//! 2. Environment variable (`CC`, `CXX`, `AR`).  Empty values
//!    count as unset.
//! 3. Config layer (`.cabin/config.toml` `[toolchain]`), when
//!    the caller supplies one.
//! 4. Matching `[target.'cfg(...)'.toolchain]` block in the
//!    workspace root manifest.
//! 5. `[toolchain]` table in the workspace root manifest.
//! 6. Cabin's built-in default lookup (`c++` / `clang++` / `g++`
//!    for the C++ compiler; `cc` / `clang` / `gcc` for the C
//!    compiler; `ar` for the archiver).  On Windows, `cl` replaces
//!    `c++` and `cc`, and the archiver list is `lib` / `llvm-lib` /
//!    `llvm-ar` / `ar`.
//!    When layers 1-5 chose a compiler for one language (the C++ one
//!    if both), the other slots first try the tool beside it, and a
//!    GCC-style choice skips the MSVC defaults (`cl`, `lib`,
//!    `llvm-lib`), so a defaulted slot does not mix in another
//!    toolchain.
//!
//! The first layer that yields a non-empty spec wins.  Whichever
//! layer wins is recorded on the resulting [`cabin_core::ResolvedTool`]
//! via [`cabin_core::ToolSource`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use camino::{Utf8Path, Utf8PathBuf};

use cabin_core::{
    ConditionalToolchainDecl, ResolvedTool, ResolvedToolchain, TargetPlatform, ToolKind,
    ToolSource, ToolSpec, ToolchainDecl, ToolchainResolutionError, ToolchainSettings,
};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

#[cfg(verus_only)]
use crate::path_search::clang_cl_name;
use crate::path_search::{
    clang_cl_suffix, find_with_exe_suffix, is_clang_cl, search_path, split_exe,
};

/// Deterministic environment lookup the resolver consults for
/// `CC` / `CXX` / `AR` / `PATH`.  Production callers wrap
/// `std::env::var_os`.  For the build machine's tools of a build with
/// `--target` they put `HOST_CC` in place of `CC`, and so on.  Tests
/// inject a hash-map-backed closure.
pub type EnvLookup<'a> = Box<dyn Fn(&str) -> Option<OsString> + 'a>;

/// Predicate the resolver uses to check whether a candidate path
/// points at an existing executable.  Production callers wrap
/// `Path::is_file`; tests pass a `HashSet<PathBuf>`-backed closure.
pub type ExecutableProbe<'a> = Box<dyn Fn(&Path) -> bool + 'a>;

/// Toolchain inputs the resolver consumes.  Production callers use
/// [`Inputs::from_process`]; tests build the struct directly with a
/// fake env and probe.
pub struct Inputs<'a> {
    /// The tools the CLI flags name.
    pub selection: &'a ToolchainDecl,
    /// The tools the config files name, between the environment
    /// variables and the manifest.
    pub config: ConfigToolchainLayer,
    pub manifest: &'a ToolchainSettings,
    pub platform: &'a TargetPlatform,
    pub env: EnvLookup<'a>,
    pub probe: ExecutableProbe<'a>,
}

/// Per-tool config-derived layer for the precedence walker.  Each
/// field is independent so a single config layer can mix sources
/// (e.g., user config sets `cxx`, workspace config sets `ar`).
#[derive(Debug, Clone, Default)]
pub struct ConfigToolchainLayer {
    pub cc: Option<ConfigToolEntry>,
    pub cxx: Option<ConfigToolEntry>,
    pub ar: Option<ConfigToolEntry>,
}

/// One config-derived tool entry. `source` must be a config-flavor
/// variant of [`ToolSource`] (`UserConfig` / `WorkspaceConfig` /
/// `PackageConfig` / `ExplicitConfig`); the resolver propagates
/// it onto the resulting [`ResolvedTool`] so metadata reports the
/// exact file the value came from.
#[derive(Debug, Clone)]
pub struct ConfigToolEntry {
    pub spec: ToolSpec,
    pub source: ToolSource,
}

impl<'a> Inputs<'a> {
    /// Inputs that read environment variables from the running
    /// process and check executables on disk, without a config layer.
    pub fn from_process(
        selection: &'a ToolchainDecl,
        manifest: &'a ToolchainSettings,
        platform: &'a TargetPlatform,
    ) -> Self {
        Self {
            selection,
            config: ConfigToolchainLayer::default(),
            manifest,
            platform,
            env: Box::new(|var| std::env::var_os(var)),
            probe: Box::new(Path::is_file),
        }
    }
}

/// Resolve a [`ResolvedToolchain`] from the supplied inputs.
///
/// `ar` and at least one of `cc` and `cxx` are required: the
/// resolver fails when neither an explicit selection nor a default
/// supplies them.  An explicit selection (CLI flag, `CC` / `CXX` env
/// var, config file, `[toolchain]` table) must resolve.  A tool
/// without one is the matching tool beside the chosen compiler, such as
/// `clang++-18` beside `clang-18`, or else comes from the documented
/// fallback list.  It is *not* an error here if no compiler is found for
/// one of the two languages.  The planner surfaces a precise
/// "missing C compiler" / "missing C++ compiler" diagnostic when
/// (and only when) a target compiles a source of that language, so
/// a C-only build needs no C++ compiler.
///
/// # Errors
/// Returns [`ToolchainResolutionError`]: `ToolNotFound` when an
/// explicitly selected tool cannot be located, `NoDefault` when the
/// archiver has neither an explicit selection nor a resolvable
/// default, `NoCompiler` when neither compiler resolves, `UnsupportedCompiler` when a
/// compiler slot names `link` or `lib` (the MSVC linker and archiver),
/// `BatchFile` when, on Windows, a resolved tool is a `.bat` / `.cmd`
/// file, and `NonUtf8Path` when a `CC` / `CXX` / `AR` value or a
/// located tool path is not UTF-8.
pub fn resolve_toolchain(
    inputs: &Inputs<'_>,
) -> Result<ResolvedToolchain, ToolchainResolutionError> {
    let cxx = resolve_explicit(ToolKind::CxxCompiler, inputs)?;
    let cc = resolve_explicit(ToolKind::CCompiler, inputs)?;
    let lead = cxx.clone().or_else(|| cc.clone());
    let lead = lead.as_ref();
    let cxx = match cxx {
        Some(cxx) => Some(cxx),
        None => resolve_default(ToolKind::CxxCompiler, lead, inputs)?,
    };
    let cc = match cc {
        Some(cc) => Some(cc),
        None => resolve_default(ToolKind::CCompiler, lead, inputs)?,
    };
    if cxx.is_none() && cc.is_none() {
        return Err(ToolchainResolutionError::NoCompiler);
    }
    let ar = match resolve_explicit(ToolKind::Archiver, inputs)? {
        Some(ar) => ar,
        None => resolve_default(ToolKind::Archiver, lead, inputs)?.ok_or(
            ToolchainResolutionError::NoDefault {
                kind: ToolKind::Archiver,
            },
        )?,
    };
    // Ninja launches each tool with `CreateProcess`, and a compiler
    // wrapper launches the compiler the same way.
    if cfg!(windows)
        && let Some(tool) = [cxx.as_ref(), Some(&ar), cc.as_ref()]
            .into_iter()
            .flatten()
            .find(|tool| is_batch_file(tool.path.as_str()))
    {
        return Err(ToolchainResolutionError::BatchFile {
            kind: tool.kind,
            path: tool.path.clone(),
            selected_from: tool.source,
        });
    }
    Ok(ResolvedToolchain { cxx, ar, cc })
}

/// Whether Windows `CreateProcess` runs `path` through `cmd.exe`: it
/// ends in `.bat` or `.cmd` in any case, after the trailing dots and
/// spaces Windows strips from a file name.  A suffix test, not
/// `extension()`, so a file named just `.cmd` counts too.  The path is
/// made absolute first so `.` and (on Windows) `..` components cannot
/// hide the name `CreateProcess` will open, as in `cache.cmd\.`.
pub(crate) fn is_batch_file(path: &str) -> bool {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.into());
    let path = path.to_string_lossy();
    let name = path.trim_end_matches(['.', ' ']).as_bytes();
    name.len() >= 4 && {
        let suffix = &name[name.len() - 4..];
        suffix.eq_ignore_ascii_case(b".bat") || suffix.eq_ignore_ascii_case(b".cmd")
    }
}

/// Resolve `kind` from the first layer above the defaults that
/// chooses it, if any.
fn resolve_explicit(
    kind: ToolKind,
    inputs: &Inputs<'_>,
) -> Result<Option<ResolvedTool>, ToolchainResolutionError> {
    let Some((spec, source)) = pick_explicit(kind, inputs)? else {
        return Ok(None);
    };
    let path = locate(&spec, &inputs.env, &inputs.probe).ok_or_else(|| {
        ToolchainResolutionError::ToolNotFound {
            kind,
            spec: spec.display(),
            selected_from: source,
        }
    })?;
    reject_unsupported_compiler(kind, &spec)?;
    resolved(kind, path, spec, source).map(Some)
}

fn resolved(
    kind: ToolKind,
    path: PathBuf,
    spec: ToolSpec,
    source: ToolSource,
) -> Result<ResolvedTool, ToolchainResolutionError> {
    let path = Utf8PathBuf::from_path_buf(path)
        .map_err(|path| ToolchainResolutionError::NonUtf8Path { kind, path })?;
    Ok(ResolvedTool {
        kind,
        path,
        spec,
        source,
    })
}

/// Resolve `kind` from the defaults: the tool beside `lead`, the
/// compiler chosen for the other language, then the fallback list,
/// without the MSVC tools beside a GCC-style `lead`.
fn resolve_default(
    kind: ToolKind,
    lead: Option<&ResolvedTool>,
    inputs: &Inputs<'_>,
) -> Result<Option<ResolvedTool>, ToolchainResolutionError> {
    // Searched beside the lead's path, but recorded in the spelling the
    // lead was chosen in, so the fingerprint does not follow where the
    // toolchain is installed.
    let beside = lead.and_then(|lead| {
        let name = sibling(&lead.path, kind)?;
        let spec = match &lead.spec {
            ToolSpec::Path(path) => ToolSpec::Path(path.with_file_name(&name)),
            ToolSpec::Name(_) => ToolSpec::Name(name.clone()),
        };
        Some((ToolSpec::Path(lead.path.with_file_name(name)), spec))
    });
    let defaults = default_fallbacks(kind)
        .iter()
        .filter(|name| lead.is_none_or(|lead| msvc_style(lead.path.as_str()) || !msvc_style(name)))
        .map(|name| {
            let spec = ToolSpec::Name((*name).to_owned());
            (spec.clone(), spec)
        });
    for (search, spec) in beside.into_iter().chain(defaults) {
        if let Some(path) = locate(&search, &inputs.env, &inputs.probe) {
            return resolved(kind, path, spec, ToolSource::Default).map(Some);
        }
    }
    Ok(None)
}

fn pick_explicit(
    kind: ToolKind,
    inputs: &Inputs<'_>,
) -> Result<Option<(ToolSpec, ToolSource)>, ToolchainResolutionError> {
    if let Some(spec) = inputs.selection.get(kind) {
        return Ok(Some((spec.clone(), ToolSource::Cli)));
    }

    if let Some(value) = (inputs.env)(kind.env_var())
        && !value.is_empty()
    {
        // The env var names a tool (a bare command or a path) and
        // becomes Cabin-owned tool-resolution state, so reject a
        // non-UTF-8 value rather than lossily mangling it into a
        // spec that would resolve to the wrong tool.
        let raw = value
            .into_string()
            .map_err(|value| ToolchainResolutionError::NonUtf8Path {
                kind,
                path: PathBuf::from(value),
            })?;
        let spec = ToolSpec::parse(raw);
        return Ok(Some((spec, ToolSource::Env)));
    }

    let configured = match kind {
        ToolKind::CCompiler => &inputs.config.cc,
        ToolKind::CxxCompiler => &inputs.config.cxx,
        ToolKind::Archiver => &inputs.config.ar,
    };
    if let Some(entry) = configured {
        return Ok(Some((entry.spec.clone(), entry.source)));
    }

    for cond in &inputs.manifest.conditional {
        if matches_condition(cond, inputs.platform)
            && let Some(spec) = cond.toolchain.get(kind)
        {
            return Ok(Some((spec.clone(), ToolSource::ManifestConditional)));
        }
    }

    if let Some(spec) = inputs.manifest.general.get(kind) {
        return Ok(Some((spec.clone(), ToolSource::Manifest)));
    }

    Ok(None)
}

fn matches_condition(cond: &ConditionalToolchainDecl, platform: &TargetPlatform) -> bool {
    // Toolchain `cfg(...)` selection is platform-only; feature and
    // compiler conditions are not supported on toolchain tables, so
    // the platform-only context is correct here.
    cond.condition
        .evaluate(&cabin_core::ConditionContext::platform_only(platform))
}

fn default_fallbacks(kind: ToolKind) -> &'static [&'static str] {
    // On Windows the default toolchain is MSVC: `cl` compiles both C and
    // C++, and `lib` is the static-library archiver.  The clang / GNU
    // names follow so an LLVM- or MinGW-based install still resolves.
    if cfg!(windows) {
        match kind {
            ToolKind::CCompiler => &["cl", "clang", "gcc"],
            ToolKind::CxxCompiler => &["cl", "clang++", "g++"],
            // MSVC `lib`, then LLVM's `llvm-lib`, then the GNU/BSD
            // `llvm-ar` / `ar`.  The two `/OUT:`-syntax archivers come
            // first because an MSVC-dialect build (`cl` or `clang-cl`)
            // needs one: an LLVM-only install commonly ships `clang-cl`
            // with `llvm-lib` but no Microsoft `lib.exe`, so without
            // `llvm-lib` here that build would fall through to `llvm-ar`
            // and be rejected as a mixed GNU/MSVC toolchain.  A GNU/Clang
            // build instead matches `llvm-ar` / `ar`, the `ar crs`-shaped
            // archivers it needs.
            ToolKind::Archiver => &["lib", "llvm-lib", "llvm-ar", "ar"],
        }
    } else {
        match kind {
            ToolKind::CCompiler => &["cc", "clang", "gcc"],
            ToolKind::CxxCompiler => &["c++", "clang++", "g++"],
            ToolKind::Archiver => &["ar"],
        }
    }
}

/// The C and C++ drivers of each GCC-style family.
const DRIVERS: [(&str, &str); 3] = [("gcc", "g++"), ("clang", "clang++"), ("cc", "c++")];

/// The file name of the `kind` tool beside `lead`, the compiler chosen
/// for the other language: the same target prefix and version suffix
/// with that family's other driver (`x86_64-w64-mingw32-g++` ->
/// `x86_64-w64-mingw32-gcc`, `clang++-18` -> `clang-18`), or its
/// archiver: `<prefix>-ar` for a target-prefixed driver, `llvm-ar`
/// beside Clang, `ar` beside GCC, and `lib` / `llvm-lib` beside `cl` /
/// `clang-cl`, which compile both languages.
fn sibling(lead: &Utf8Path, kind: ToolKind) -> Option<String> {
    let file = lead.file_name()?.to_ascii_lowercase();
    let (stem, exe) = split_exe(&file);
    let name = match (stem, clang_cl_suffix(stem), kind) {
        ("cl", _, ToolKind::Archiver) => format!("lib{exe}"),
        (_, Some(version), ToolKind::Archiver) => format!("llvm-lib{version}{exe}"),
        ("cl", ..) | (_, Some(_), _) => file.clone(),
        _ => {
            let mut parts: Vec<&str> = stem.split('-').collect();
            let at = parts
                .iter()
                .rposition(|part| DRIVERS.iter().any(|(c, cxx)| part == c || part == cxx))?;
            let (c, cxx) = DRIVERS
                .into_iter()
                .find(|(c, cxx)| parts[at] == *c || parts[at] == *cxx)?;
            // `lead` drives the other language; a name read otherwise
            // (`afl-clang-fast++`) has no sibling.
            match kind {
                ToolKind::CCompiler if parts[at] == cxx => parts[at] = c,
                ToolKind::CxxCompiler if parts[at] == c => parts[at] = cxx,
                ToolKind::CCompiler | ToolKind::CxxCompiler => return None,
                ToolKind::Archiver if at > 0 => {
                    parts.truncate(at);
                    parts.push("ar");
                }
                ToolKind::Archiver if c == "clang" => parts[at] = "llvm-ar",
                ToolKind::Archiver => parts = vec!["ar"],
            }
            format!("{}{exe}", parts.join("-"))
        }
    };
    Some(name)
}

/// Whether `name` (a tool's command or path) speaks the MSVC
/// command-line dialect.
fn msvc_style(name: &str) -> bool {
    let file = Utf8Path::new(name)
        .file_name()
        .unwrap_or(name)
        .to_ascii_lowercase();
    let stem = split_exe(&file).0;
    let unversioned = stem
        .rsplit_once('-')
        .filter(|(_, version)| version.bytes().all(|b| b.is_ascii_digit()))
        .map_or(stem, |(name, _)| name);
    is_msvc_tool(stem, unversioned)
}

verus! {

/// Whether the choice of default tools takes the compiler or archiver of
/// this name for an MSVC-style tool.  `stem` is its lowercase name
/// without `.exe`.  `unversioned` is `stem` without its last `-` and what
/// follows, if that is only ASCII digits or nothing: `llvm-lib` for
/// `llvm-lib-18`.
fn is_msvc_tool(stem: &str, unversioned: &str) -> (yes: bool)
    ensures
        yes == (clang_cl_name(stem.spec_bytes()) || unversioned@ == "cl"@ || unversioned@ == "lib"@
            || unversioned@ == "llvm-lib"@),
{
    is_clang_cl(stem) || unversioned == "cl" || unversioned == "lib" || unversioned == "llvm-lib"
}

} // verus!

fn reject_unsupported_compiler(
    kind: ToolKind,
    spec: &ToolSpec,
) -> Result<(), ToolchainResolutionError> {
    if !matches!(kind, ToolKind::CCompiler | ToolKind::CxxCompiler) {
        return Ok(());
    }
    let display = spec.display();
    let basename = Utf8Path::new(&display)
        .file_name()
        .unwrap_or(&display)
        .to_ascii_lowercase();
    let stem = basename.trim_end_matches(".exe");
    // `link` (the MSVC linker) and `lib` (the MSVC archiver) are never
    // compilers, so naming one for a C/C++ slot is a mistake caught here.
    if matches!(stem, "link" | "lib") {
        return Err(ToolchainResolutionError::UnsupportedCompiler {
            kind,
            spec: spec.display(),
        });
    }
    Ok(())
}

pub(crate) fn locate<F, P>(spec: &ToolSpec, env: &F, probe: &P) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<OsString> + ?Sized,
    P: Fn(&Path) -> bool + ?Sized,
{
    let found = match spec {
        ToolSpec::Path(path) => {
            if probe(path.as_std_path()) {
                Some(path.as_std_path().to_path_buf())
            } else {
                find_with_exe_suffix(path.as_std_path(), probe)
            }
        }
        // On Windows without an activated MSVC environment, `cl` /
        // `lib` / `link` are not on `PATH`; fall back to discovering
        // them from the registry so a build works vcvars-free.
        ToolSpec::Name(name) => {
            search_path(name, env, probe).or_else(|| crate::msvc::msvc_tool_path(name))
        }
    }?;
    // Ninja runs commands from the build directory, so a path found
    // relative to the current directory (or, on Windows, to its drive)
    // is anchored to it.  `absolute` keeps a symlink's name, which picks
    // a driver mode (`clang++`).
    if found.is_absolute() {
        Some(found)
    } else {
        std::path::absolute(found).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;
    use std::collections::HashSet;

    fn host() -> TargetPlatform {
        let mut p = TargetPlatform::current();
        p.os = "linux".into();
        p
    }

    fn make_inputs<'a>(
        selection: &'a ToolchainDecl,
        manifest: &'a ToolchainSettings,
        platform: &'a TargetPlatform,
        env: std::collections::HashMap<&'static str, OsString>,
        existing: HashSet<PathBuf>,
    ) -> Inputs<'a> {
        Inputs {
            selection,
            config: ConfigToolchainLayer::default(),
            manifest,
            platform,
            env: Box::new(move |k| env.get(k).cloned()),
            probe: Box::new(move |p| std::path::absolute(p).is_ok_and(|p| existing.contains(&p))),
        }
    }

    /// `p` as resolution anchors it: unchanged on Unix, on the current
    /// drive on Windows.
    fn abs(p: &str) -> Utf8PathBuf {
        Utf8PathBuf::from_path_buf(std::path::absolute(p).unwrap()).unwrap()
    }

    fn path_set(items: &[&str]) -> HashSet<PathBuf> {
        items
            .iter()
            .map(|p| std::path::absolute(p).unwrap())
            .collect()
    }

    fn fake_env(
        items: &[(&'static str, &str)],
    ) -> std::collections::HashMap<&'static str, OsString> {
        let mut env = std::collections::HashMap::new();
        for (k, v) in items {
            env.insert(*k, OsString::from(*v));
        }
        env
    }

    #[test]
    fn defaults_pick_first_existing_compiler() {
        let selection = ToolchainDecl::default();
        let manifest = ToolchainSettings::default();
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let existing = path_set(&["/usr/bin/clang++", "/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let resolved = resolve_toolchain(&inputs).unwrap();
        assert_eq!(resolved.cxx.as_ref().unwrap().path, abs("/usr/bin/clang++"));
        assert_eq!(resolved.cxx.as_ref().unwrap().source, ToolSource::Default);
        assert_eq!(resolved.ar.source, ToolSource::Default);
        assert!(resolved.cc.is_none());
    }

    #[test]
    fn cli_overrides_env_and_manifest() {
        let mut manifest = ToolchainSettings::default();
        manifest.general.cxx = Some(ToolSpec::Name("g++".into()));
        let selection = ToolchainDecl {
            cxx: Some(ToolSpec::Name("clang++".into())),
            ..Default::default()
        };
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin"), ("CXX", "/usr/bin/g++")]);
        let existing = path_set(&["/usr/bin/clang++", "/usr/bin/g++", "/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let r = resolve_toolchain(&inputs).unwrap();
        assert_eq!(r.cxx.as_ref().unwrap().path, abs("/usr/bin/clang++"));
        assert_eq!(r.cxx.as_ref().unwrap().source, ToolSource::Cli);
    }

    #[test]
    fn relative_path_is_anchored_to_the_current_directory() {
        let manifest = ToolchainSettings::default();
        let selection = ToolchainDecl {
            cxx: Some(ToolSpec::parse("./bin/clang++")),
            ..Default::default()
        };
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let existing = path_set(&["./bin/clang++", "/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let r = resolve_toolchain(&inputs).unwrap();
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(
            r.cxx.as_ref().unwrap().path,
            cwd.join("bin").join("clang++")
        );
        assert_eq!(
            r.cxx.as_ref().unwrap().spec,
            ToolSpec::parse("./bin/clang++")
        );
    }

    // Ninja may run from a build directory on another drive.
    #[cfg(windows)]
    #[test]
    fn a_path_rooted_without_a_drive_gets_the_current_drive() {
        let manifest = ToolchainSettings::default();
        let selection = ToolchainDecl {
            cxx: Some(ToolSpec::parse(r"\tools\cl.exe")),
            ..Default::default()
        };
        let host = host();
        let env = fake_env(&[("PATH", r"\tools")]);
        let existing = path_set(&[r"\tools\cl.exe", r"\tools\lib.exe"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let r = resolve_toolchain(&inputs).unwrap();
        assert!(
            r.cxx.as_ref().unwrap().path.is_absolute(),
            "{}",
            r.cxx.as_ref().unwrap().path
        );
        assert_eq!(r.cxx.as_ref().unwrap().path, abs(r"\tools\cl.exe"));
    }

    #[test]
    fn env_overrides_manifest() {
        let mut manifest = ToolchainSettings::default();
        manifest.general.cxx = Some(ToolSpec::Name("g++".into()));
        let selection = ToolchainDecl::default();
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin"), ("CXX", "/usr/bin/clang++")]);
        let existing = path_set(&["/usr/bin/clang++", "/usr/bin/g++", "/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let r = resolve_toolchain(&inputs).unwrap();
        assert_eq!(r.cxx.as_ref().unwrap().path, abs("/usr/bin/clang++"));
        assert_eq!(r.cxx.as_ref().unwrap().source, ToolSource::Env);
    }

    #[test]
    fn empty_env_is_treated_as_unset() {
        let mut manifest = ToolchainSettings::default();
        manifest.general.cxx = Some(ToolSpec::Name("g++".into()));
        let selection = ToolchainDecl::default();
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin"), ("CXX", "")]);
        let existing = path_set(&["/usr/bin/g++", "/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let r = resolve_toolchain(&inputs).unwrap();
        assert_eq!(r.cxx.as_ref().unwrap().source, ToolSource::Manifest);
        assert_eq!(r.cxx.as_ref().unwrap().path, abs("/usr/bin/g++"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_env_value_is_rejected() {
        use std::os::unix::ffi::OsStringExt;
        // A `CXX` set to non-UTF-8 bytes is a tool-resolution input;
        // it must be rejected with a typed error, never lossily
        // converted into a spec that resolves to the wrong tool.
        let manifest = ToolchainSettings::default();
        let selection = ToolchainDecl::default();
        let host = host();
        let mut env: std::collections::HashMap<&'static str, OsString> =
            std::collections::HashMap::new();
        env.insert("PATH", OsString::from("/usr/bin"));
        env.insert("CXX", OsString::from_vec(vec![0xff]));
        let existing = path_set(&["/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let err = resolve_toolchain(&inputs).unwrap_err();
        assert_matches!(
            err,
            ToolchainResolutionError::NonUtf8Path {
                kind: ToolKind::CxxCompiler,
                ..
            }
        );
    }

    #[test]
    fn matching_target_cfg_overrides_general_manifest() {
        let manifest = ToolchainSettings {
            general: ToolchainDecl {
                cxx: Some(ToolSpec::Name("g++".into())),
                ..Default::default()
            },
            conditional: vec![ConditionalToolchainDecl {
                condition: cabin_core::Condition::KeyValue {
                    key: cabin_core::ConditionKey::Os,
                    value: "linux".into(),
                },
                toolchain: ToolchainDecl {
                    cxx: Some(ToolSpec::Name("clang++".into())),
                    ..Default::default()
                },
            }],
        };
        let selection = ToolchainDecl::default();
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let existing = path_set(&["/usr/bin/clang++", "/usr/bin/g++", "/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let r = resolve_toolchain(&inputs).unwrap();
        assert_eq!(r.cxx.as_ref().unwrap().path, abs("/usr/bin/clang++"));
        assert_eq!(
            r.cxx.as_ref().unwrap().source,
            ToolSource::ManifestConditional
        );
    }

    #[test]
    fn non_matching_target_cfg_is_skipped() {
        let manifest = ToolchainSettings {
            general: ToolchainDecl {
                cxx: Some(ToolSpec::Name("g++".into())),
                ..Default::default()
            },
            conditional: vec![ConditionalToolchainDecl {
                condition: cabin_core::Condition::KeyValue {
                    key: cabin_core::ConditionKey::Os,
                    value: "macos".into(),
                },
                toolchain: ToolchainDecl {
                    cxx: Some(ToolSpec::Name("clang++".into())),
                    ..Default::default()
                },
            }],
        };
        let selection = ToolchainDecl::default();
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let existing = path_set(&["/usr/bin/clang++", "/usr/bin/g++", "/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let r = resolve_toolchain(&inputs).unwrap();
        assert_eq!(r.cxx.as_ref().unwrap().path, abs("/usr/bin/g++"));
        assert_eq!(r.cxx.as_ref().unwrap().source, ToolSource::Manifest);
    }

    #[test]
    fn missing_explicit_cxx_errors_clearly() {
        let selection = ToolchainDecl {
            cxx: Some(ToolSpec::Name("clang++-99".into())),
            ..Default::default()
        };
        let manifest = ToolchainSettings::default();
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let existing = path_set(&["/usr/bin/g++", "/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let err = resolve_toolchain(&inputs).unwrap_err();
        match err {
            ToolchainResolutionError::ToolNotFound {
                kind,
                spec,
                selected_from,
            } => {
                assert_eq!(kind, ToolKind::CxxCompiler);
                assert_eq!(spec, "clang++-99");
                assert_eq!(selected_from, ToolSource::Cli);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn cl_exe_resolves_as_a_supported_compiler() {
        let selection = ToolchainDecl {
            cxx: Some(ToolSpec::Name("cl.exe".into())),
            ..Default::default()
        };
        let manifest = ToolchainSettings::default();
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let existing = path_set(&["/usr/bin/cl.exe", "/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let resolved = resolve_toolchain(&inputs).unwrap();
        assert_eq!(resolved.cxx.as_ref().unwrap().path, abs("/usr/bin/cl.exe"));
    }

    #[test]
    fn lib_named_as_a_compiler_is_rejected() {
        let selection = ToolchainDecl {
            cxx: Some(ToolSpec::Name("lib".into())),
            ..Default::default()
        };
        let manifest = ToolchainSettings::default();
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let existing = path_set(&["/usr/bin/lib", "/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let err = resolve_toolchain(&inputs).unwrap_err();
        assert_matches!(
            err,
            ToolchainResolutionError::UnsupportedCompiler {
                kind: ToolKind::CxxCompiler,
                ..
            }
        );
    }

    #[test]
    fn batch_files_are_recognized_as_windows_resolves_them() {
        for path in [
            "C:/zig/zig-cc.cmd",
            "zig-cc.BAT",
            "zig-cc.Cmd. .",
            "cc.bat ",
            "C:/tools/.cmd",
            ".bat",
            "/tools/cache.cmd/.",
            #[cfg(windows)]
            r"C:\tools\cache.cmd\x\..",
        ] {
            assert!(is_batch_file(path), "{path}");
        }
        for path in ["cl.exe", "clang++", "cmd", "cc.bat.exe", "bat"] {
            assert!(!is_batch_file(path), "{path}");
        }
    }

    #[test]
    fn a_batch_file_tool_is_rejected_on_windows() {
        let selection = ToolchainDecl {
            cc: Some(ToolSpec::Name("/zig/zig-cc.cmd".into())),
            ..Default::default()
        };
        let manifest = ToolchainSettings::default();
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let existing = path_set(&["/zig/zig-cc.cmd", "/usr/bin/clang++", "/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let result = resolve_toolchain(&inputs);
        if cfg!(windows) {
            assert_matches!(
                result,
                Err(ToolchainResolutionError::BatchFile {
                    kind: ToolKind::CCompiler,
                    selected_from: ToolSource::Cli,
                    ..
                })
            );
        } else {
            assert!(result.is_ok());
        }
    }

    #[test]
    fn no_compiler_anywhere_returns_no_compiler() {
        let selection = ToolchainDecl::default();
        let manifest = ToolchainSettings::default();
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let existing = path_set(&["/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let err = resolve_toolchain(&inputs).unwrap_err();
        assert_eq!(err, ToolchainResolutionError::NoCompiler);
    }

    #[test]
    fn a_c_compiler_alone_resolves_without_a_cxx_compiler() {
        let selection = ToolchainDecl::default();
        let manifest = ToolchainSettings::default();
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin")]);
        // `clang` and `ar` are on both hosts' fallback lists.
        let existing = path_set(&["/usr/bin/clang", "/usr/bin/ar"]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let resolved = resolve_toolchain(&inputs).unwrap();
        assert_eq!(resolved.cxx, None);
        assert_eq!(resolved.cc.as_ref().unwrap().path, abs("/usr/bin/clang"));
        assert_eq!(resolved.lead().kind, ToolKind::CCompiler);
    }

    #[test]
    fn config_layer_wins_when_no_cli_or_env_value_is_set() {
        let selection = ToolchainDecl::default();
        let mut manifest = ToolchainSettings::default();
        manifest.general.cxx = Some(ToolSpec::Name("g++".into()));
        let host = host();
        let layer = ConfigToolchainLayer {
            cxx: Some(ConfigToolEntry {
                spec: ToolSpec::Name("clang++".into()),
                source: ToolSource::WorkspaceConfig,
            }),
            ..Default::default()
        };
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let existing = path_set(&["/usr/bin/clang++", "/usr/bin/g++", "/usr/bin/ar"]);
        let mut inputs = make_inputs(&selection, &manifest, &host, env, existing);
        inputs.config = layer;
        let resolved = resolve_toolchain(&inputs).unwrap();
        assert_eq!(resolved.cxx.as_ref().unwrap().path, abs("/usr/bin/clang++"));
        assert_eq!(
            resolved.cxx.as_ref().unwrap().source,
            ToolSource::WorkspaceConfig
        );
    }

    #[test]
    fn env_overrides_config_layer() {
        let selection = ToolchainDecl::default();
        let manifest = ToolchainSettings::default();
        let host = host();
        let layer = ConfigToolchainLayer {
            cxx: Some(ConfigToolEntry {
                spec: ToolSpec::Name("g++".into()),
                source: ToolSource::UserConfig,
            }),
            ..Default::default()
        };
        let env = fake_env(&[("PATH", "/usr/bin"), ("CXX", "/usr/bin/clang++")]);
        let existing = path_set(&["/usr/bin/clang++", "/usr/bin/g++", "/usr/bin/ar"]);
        let mut inputs = make_inputs(&selection, &manifest, &host, env, existing);
        inputs.config = layer;
        let resolved = resolve_toolchain(&inputs).unwrap();
        assert_eq!(resolved.cxx.as_ref().unwrap().source, ToolSource::Env);
        assert_eq!(resolved.cxx.as_ref().unwrap().path, abs("/usr/bin/clang++"));
    }

    #[test]
    fn config_layer_overrides_manifest() {
        let selection = ToolchainDecl::default();
        let mut manifest = ToolchainSettings::default();
        manifest.general.cxx = Some(ToolSpec::Name("g++".into()));
        let host = host();
        let layer = ConfigToolchainLayer {
            cxx: Some(ConfigToolEntry {
                spec: ToolSpec::Name("clang++".into()),
                source: ToolSource::PackageConfig,
            }),
            ..Default::default()
        };
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let existing = path_set(&["/usr/bin/clang++", "/usr/bin/g++", "/usr/bin/ar"]);
        let mut inputs = make_inputs(&selection, &manifest, &host, env, existing);
        inputs.config = layer;
        let resolved = resolve_toolchain(&inputs).unwrap();
        assert_eq!(
            resolved.cxx.as_ref().unwrap().source,
            ToolSource::PackageConfig
        );
        assert_eq!(resolved.cxx.as_ref().unwrap().path, abs("/usr/bin/clang++"));
    }

    #[test]
    fn explicit_cc_is_resolved_when_requested() {
        let selection = ToolchainDecl {
            cc: Some(ToolSpec::Name("clang".into())),
            ..Default::default()
        };
        let manifest = ToolchainSettings::default();
        let host = host();
        let env = fake_env(&[("PATH", "/usr/bin")]);
        // `clang++` is in the default C++ fallback list on every host
        // (`c++ / clang++ / g++` on Unix, `cl / clang++ / g++` on
        // Windows), so the required `cxx` resolves regardless of the
        // platform's default order - the focus here is the explicit
        // `cc`.
        let existing = path_set(&[
            "/usr/bin/clang",
            "/usr/bin/clang++",
            "/usr/bin/c++",
            "/usr/bin/ar",
        ]);
        let inputs = make_inputs(&selection, &manifest, &host, env, existing);
        let r = resolve_toolchain(&inputs).unwrap();
        let cc = r.cc.expect("explicit C compiler resolved");
        assert_eq!(cc.path, abs("/usr/bin/clang"));
        assert_eq!(cc.source, ToolSource::Cli);
    }

    #[test]
    fn defaulted_slots_take_the_chosen_compilers_siblings() {
        let manifest = ToolchainSettings::default();
        let host = host();
        let selection = ToolchainDecl {
            cxx: Some(ToolSpec::Name("x86_64-w64-mingw32-g++".into())),
            ..Default::default()
        };
        let existing = path_set(&[
            "/usr/bin/x86_64-w64-mingw32-g++",
            "/usr/bin/x86_64-w64-mingw32-gcc",
            "/usr/bin/x86_64-w64-mingw32-ar",
            "/usr/bin/cc",
            "/usr/bin/ar",
        ]);
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let r =
            resolve_toolchain(&make_inputs(&selection, &manifest, &host, env, existing)).unwrap();
        let cc = r.cc.unwrap();
        assert_eq!(cc.path, abs("/usr/bin/x86_64-w64-mingw32-gcc"));
        assert_eq!(cc.spec, ToolSpec::Name("x86_64-w64-mingw32-gcc".into()));
        assert_eq!(cc.source, ToolSource::Default);
        assert_eq!(r.ar.path, abs("/usr/bin/x86_64-w64-mingw32-ar"));

        // A chosen C compiler names the C++ compiler and archiver.
        let selection = ToolchainDecl {
            cc: Some(ToolSpec::parse("/opt/llvm/bin/clang-18")),
            ..Default::default()
        };
        let existing = path_set(&[
            "/opt/llvm/bin/clang-18",
            "/opt/llvm/bin/clang++-18",
            "/opt/llvm/bin/llvm-ar-18",
            "/usr/bin/c++",
            "/usr/bin/ar",
        ]);
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let r =
            resolve_toolchain(&make_inputs(&selection, &manifest, &host, env, existing)).unwrap();
        assert_eq!(
            r.cxx.as_ref().unwrap().path,
            abs("/opt/llvm/bin/clang++-18")
        );
        assert_eq!(
            r.cxx.as_ref().unwrap().spec,
            ToolSpec::parse("/opt/llvm/bin/clang++-18")
        );
        assert_eq!(r.ar.path, abs("/opt/llvm/bin/llvm-ar-18"));

        // Windows spells names in any case.
        let selection = ToolchainDecl {
            cxx: Some(ToolSpec::parse("/vc/bin/CL.EXE")),
            ..Default::default()
        };
        let existing = path_set(&["/vc/bin/CL.EXE", "/vc/bin/lib.exe", "/usr/bin/ar"]);
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let r =
            resolve_toolchain(&make_inputs(&selection, &manifest, &host, env, existing)).unwrap();
        assert_eq!(r.ar.path, abs("/vc/bin/lib.exe"));

        let selection = ToolchainDecl {
            cxx: Some(ToolSpec::parse("/llvm/clang-cl-18")),
            ..Default::default()
        };
        let existing = path_set(&["/llvm/clang-cl-18", "/llvm/llvm-lib-18", "/usr/bin/ar"]);
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let r =
            resolve_toolchain(&make_inputs(&selection, &manifest, &host, env, existing)).unwrap();
        assert_eq!(r.ar.path, abs("/llvm/llvm-lib-18"));
        assert_eq!(r.cc.unwrap().path, abs("/llvm/clang-cl-18"));

        // Not a C++ driver name, so no C sibling: not the lead itself.
        let selection = ToolchainDecl {
            cxx: Some(ToolSpec::Name("afl-clang-fast++".into())),
            ..Default::default()
        };
        let existing = path_set(&["/usr/bin/afl-clang-fast++", "/usr/bin/gcc", "/usr/bin/ar"]);
        let env = fake_env(&[("PATH", "/usr/bin")]);
        let r =
            resolve_toolchain(&make_inputs(&selection, &manifest, &host, env, existing)).unwrap();
        assert_eq!(r.cc.unwrap().path, abs("/usr/bin/gcc"));
    }

    /// Only Windows defaults to MSVC tools.
    #[cfg(windows)]
    #[test]
    fn a_gcc_style_choice_skips_the_msvc_defaults() {
        let selection = ToolchainDecl {
            cxx: Some(ToolSpec::Name("clang++".into())),
            ..Default::default()
        };
        let manifest = ToolchainSettings::default();
        let host = host();
        let env = fake_env(&[("PATH", "/bin")]);
        let existing = path_set(&[
            "/bin/clang++.exe",
            "/bin/cl.exe",
            "/bin/gcc.exe",
            "/bin/lib.exe",
            "/bin/ar.exe",
        ]);
        let r =
            resolve_toolchain(&make_inputs(&selection, &manifest, &host, env, existing)).unwrap();
        assert_eq!(r.cc.unwrap().path, abs("/bin/gcc.exe"));
        assert_eq!(r.ar.path, abs("/bin/ar.exe"));
    }

    /// There is no `llvm-lib` with the same suffix, so the defaults are
    /// tried, MSVC's first.
    #[cfg(windows)]
    #[test]
    fn a_clang_cl_of_any_suffix_archives_with_an_msvc_tool() {
        let selection = ToolchainDecl {
            cxx: Some(ToolSpec::Name("clang-cl-18.1".into())),
            ..Default::default()
        };
        let manifest = ToolchainSettings::default();
        let host = host();
        let env = fake_env(&[("PATH", "/bin")]);
        let existing = path_set(&[
            "/bin/clang-cl-18.1.exe",
            "/bin/lib.exe",
            "/bin/llvm-lib.exe",
            "/bin/llvm-ar.exe",
            "/bin/ar.exe",
        ]);
        let r =
            resolve_toolchain(&make_inputs(&selection, &manifest, &host, env, existing)).unwrap();
        assert_eq!(r.cc.unwrap().path, abs("/bin/clang-cl-18.1.exe"));
        assert_eq!(r.ar.path, abs("/bin/lib.exe"));
    }

    #[test]
    fn clang_cl_speaks_the_msvc_dialect_under_any_suffix() {
        for name in [
            "clang-cl",
            "clang-cl.exe",
            "/llvm/clang-cl-18.1",
            "clang-cl-18-rc1",
            "Clang-CL-next.exe",
        ] {
            assert!(msvc_style(name), "{name}");
        }
        for name in ["clang-18", "clang-clx"] {
            assert!(!msvc_style(name), "{name}");
        }
    }
}
