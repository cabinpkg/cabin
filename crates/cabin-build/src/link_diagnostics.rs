//! Post-link-failure diagnostics.
//!
//! When a ninja link action fails, cabin has structured information
//! the raw linker output lacks: which target failed (from ninja's
//! `FAILED:` line), which package owns it, what that package's
//! dependency tables declare, and what the target's own `deps =`
//! list links.  A dependency table makes a dep *available*;
//! `[target.X].deps` is what gets passed to the linker, so a name
//! declared in the first but missing from the second is reported.
//!
//! The same gap surfaces one step earlier for header-only use: a
//! compile that cannot find an included header, because a dep's
//! include directories reach a target only through `deps`.
//!
//! This module is the parser + matcher.  The CLI calls
//! [`diagnose`] with captured ninja output and a closure that
//! resolves a `(package, target)` pair to its dependency picture;
//! the resulting [`LinkDiagnostic`] is rendered into a hint.

use std::collections::{BTreeMap, BTreeSet};

use cabin_driver::Dialect;

use crate::layout::{PLUGIN_DIR, SHARED_LIBRARY_DIR};

/// Parsed picture of one failing link action.  Only the *first*
/// failure ninja reports is extracted; secondary failures in a
/// parallel build are not surfaced (the user fixes one, re-runs,
/// gets the next).
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct LinkFailure {
    /// Package name owning the target, derived from the
    /// `/packages/<package>/` segment cabin's planner embeds in
    /// every output path.
    pub package: String,
    /// Target name - the binary or library that failed to link.
    pub target: String,
}

/// What the dep walk in the loaded workspace tells us about a
/// failing target.  Built by the CLI from the loaded `PackageGraph`
/// and passed to [`diagnose`] via the lookup closure.
#[derive(Debug, Clone)]
pub struct TargetDepInfo {
    /// Names of the package's dependencies active in this build (the
    /// caller applies the planner's platform, dev, and optional-feature
    /// filters), each mapped to the manifest table declaring it.
    pub package_deps: BTreeMap<String, String>,
    /// Names appearing in `[target.<name>].deps` for the failing
    /// target.
    pub target_deps: BTreeSet<String>,
}

/// Diagnostic shape.  The CLI calls [`render`] to format it.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum LinkDiagnostic {
    /// The package declares one or more dependencies the failing
    /// target's `deps =` doesn't link.
    DeclaredButUnlinked {
        package: String,
        target: String,
        /// Every declared name absent from `target.deps`, sorted, with
        /// the manifest table declaring it.
        unlinked: Vec<(String, String)>,
        /// Which action exposed the gap.
        step: FailedStep,
    },
}

/// The failing action behind a [`LinkDiagnostic`].
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum FailedStep {
    /// The link (or archive) action.
    Link,
    /// A compile that could not find an included header.
    MissingHeader,
}

/// Top-level entry point.  Parses Ninja's captured `output` (stdout,
/// which carries each failed action's banner and diagnostics, plus
/// stderr) from a build lowered for `dialect`, walks the captured
/// failure(s), and consults `lookup_deps` to compute the gap.
/// Returns the first applicable diagnostic, or `None` if the output
/// does not look like a recognizable link failure or missing-header
/// compile failure.
pub fn diagnose<F>(output: &str, dialect: Dialect, lookup_deps: F) -> Option<LinkDiagnostic>
where
    F: Fn(&str, &str) -> Option<TargetDepInfo>,
{
    let (candidates, missing_header) = find_failed_target(output, dialect)?;
    // The path parse cannot tell a bare package dir from a scope
    // dir, or the planner's `/packages/` anchor from a source dir of
    // that name, so a failure line yields several readings; the first
    // one the workspace graph recognizes wins.
    for (step, package, target) in candidates {
        let Some(info) = lookup_deps(&package, &target) else {
            continue;
        };
        // Any other compile error is the user's code, not a missing dep.
        if step == FailedStep::MissingHeader && !missing_header {
            return None;
        }
        let unlinked: Vec<(String, String)> = info
            .package_deps
            .into_iter()
            .filter(|(name, _)| !info.target_deps.contains(name))
            .collect();

        if unlinked.is_empty() {
            return None;
        }
        return Some(LinkDiagnostic::DeclaredButUnlinked {
            package,
            target,
            unlinked,
            step,
        });
    }
    None
}

/// Whether a compiler output line is an "included header not found"
/// error: Clang (`fatal error: 'x.h' file not found`), GCC
/// (`fatal error: x.h: No such file or directory`), or MSVC
/// (`fatal error C1083: Cannot open include file: 'x.h': No such file
/// or directory`).
fn is_missing_header(line: &str) -> bool {
    (line.contains("fatal error") && line.contains("file not found"))
        || (line.contains("fatal error:") && line.contains(": No such file or directory"))
        || (line.contains("C1083: Cannot open include file")
            && line.contains("No such file or directory"))
}

/// Render a diagnostic as the multi-line text cabin emits to
/// stderr.  The CLI's reporter prepends the styled `help:` lead-in
/// and indents continuation lines, so this body is plain: one
/// logical paragraph per blank-line-separated block, each line
/// short enough to live under a six-column indent without
/// re-wrapping on an 80-column terminal, except a line naming a
/// `[target.'cfg(...)'.<kind>]` table, which grows with the condition.
///
/// Code blocks (TOML snippets) are indented four spaces inside
/// the body; combined with the reporter's six-space indent that
/// puts them at column ten.
pub fn render(diag: &LinkDiagnostic) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let LinkDiagnostic::DeclaredButUnlinked {
        package,
        target,
        unlinked,
        step,
    } = diag;
    let mut by_table: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (name, table) in unlinked {
        by_table.entry(table).or_default().push(name);
    }
    let declared = by_table
        .iter()
        .map(|(table, names)| format!("`{}` in `{table}`", names.join("`, `")))
        .collect::<Vec<_>>()
        .join("\nand ");
    let first = &unlinked[0].0;
    let (gap, role) = match step {
        FailedStep::Link => ("does not link it.", "what actually gets linked."),
        FailedStep::MissingHeader => (
            "does not list it in `deps`.",
            "what puts its headers on the include path\n\
             and links it.",
        ),
    };
    let _ = write!(
        out,
        r#"package `{package}` declares {declared},
but `[target.{target}]` {gap}

Declaring a dependency makes it available; each target's
`deps =` list is {role}

Add the dep to the target:

    [target.{target}]
    # ...existing fields...
    deps = ["{first}"]
"#
    );
    out
}

// -------------------------------------------------------------
// Parsing
// -------------------------------------------------------------

/// Parse Ninja's captured `output` for the first recognizable failed
/// action.
/// Returns the failing target's candidate identities (package +
/// target name) in the order [`diagnose`] tries them: per
/// `/packages/` anchor, the bare reading first, then - when the path
/// is deep enough - the scoped `<scope>/<name>` reading.  A
/// three-component `<scope>/<name>/<file>` output has only the scoped
/// reading, since a bare package writes there only under `obj/`.  The
/// caller resolves the ambiguity against the loaded workspace.
pub fn parse_link_failure_candidates(output: &str, dialect: Dialect) -> Vec<LinkFailure> {
    find_failed_target(output, dialect)
        .map_or_default(|(candidates, _)| candidates)
        .into_iter()
        .map(|(_, package, target)| LinkFailure { package, target })
        .collect()
}

/// Recover the declared target name from a link-action output
/// filename by inverting [`Dialect::static_library_name`] and
/// [`Dialect::executable_name`]:
///
/// * GCC/Clang: `lib<name>.a` for static libraries, `<name>` for
///   executables (`<name>.exe` for Windows, which [`readings`] also
///   tries)
/// * MSVC: `<name>.lib` for static libraries, `<name>.exe` for
///   executables
///
/// Only the dialect's own wrapper is stripped, and only once - a
/// literal target named `tool.a` or `tool.exe` would otherwise be
/// misread as `tool` and the workspace-graph lookup would miss it,
/// silently suppressing the link hint.  Names that do not match
/// the dialect's patterns round-trip unchanged.
fn extract_target_name(filename: &str, dialect: Dialect) -> &str {
    let stem = match dialect {
        Dialect::GnuLike => filename.strip_circumfix("lib", ".a"),
        Dialect::Msvc => filename
            .strip_suffix(".exe")
            .or_else(|| filename.strip_suffix(".lib")),
    };
    stem.filter(|s| !s.is_empty()).unwrap_or(filename)
}

/// One `(step, package, target)` reading of a failed action's path.
type Reading = (FailedStep, String, String);

/// Find the first `FAILED:` line in Ninja's output and pull the
/// `(step, package, target)` readings out of the path it points at,
/// plus whether that action's own output reports a missing header.
///
/// Cabin's planner emits link-action outputs directly in the package
/// build dir - `<build_dir>/<profile>/packages/<package>/<target>`
/// for a bare package and `.../packages/<scope>/<name>/<target>` for
/// a scoped one - and compile outputs under its `obj/<target>/`
/// subdirectory, so the segments after `/packages/` are the
/// load-bearing signal.  Anything before `/packages/` is
/// platform-dependent build-root noise.  A two-component tail is a
/// bare link output and a three-component tail a scoped one, since a
/// bare package writes nothing at that depth; a deeper tail is an
/// object file, or a shared library or plugin in the directory named
/// after its target ([`SHARED_LIBRARY_DIR`], [`PLUGIN_DIR`]).
fn find_failed_target(output: &str, dialect: Dialect) -> Option<(Vec<Reading>, bool)> {
    let mut lines = output.lines();
    while let Some(line) = lines.next() {
        // The rest of the line is one or more space-separated
        // output paths (ninja's `FAILED:` lists every output of
        // the failing edge); only the planner's own output sits
        // under `/packages/`.
        let Some(rest) = line.trim_start().strip_prefix("FAILED:") else {
            continue;
        };
        for token in rest.split_whitespace() {
            // Normalize Windows-style separators so one split on
            // `/` anchors the parse on every platform.  Cabin's
            // planner emits the same logical layout regardless of
            // OS; only the separator differs.
            let normalized = token.replace('\\', "/");
            let parts: Vec<&str> = normalized.split('/').collect();
            // Read every `packages` component as an anchor, the last
            // one first: `--build-dir` can itself contain one (e.g.
            // `/tmp/packages/out`), an object's source path can contain
            // one after the planner's, and a package can be named one.
            let candidates: Vec<_> = (0..parts.len())
                .rev()
                .filter(|&idx| parts[idx] == "packages")
                .flat_map(|idx| readings(&parts[idx + 1..], dialect))
                .collect();
            if !candidates.is_empty() {
                // The action's own output runs up to the next banner;
                // later ones belong to other jobs of a parallel build.
                let missing_header = lines
                    .take_while(|line| !line.trim_start().starts_with("FAILED:"))
                    .any(is_missing_header);
                return Some((candidates, missing_header));
            }
        }
    }
    None
}

/// The `(step, package, target)` readings of the path segments after
/// a `/packages/` anchor, see [`find_failed_target`].
fn readings(tail: &[&str], dialect: Dialect) -> Vec<Reading> {
    // A GCC/Clang `<name>.exe` is a Windows executable or a target
    // named so; the caller tries both against the workspace.
    let link = |pkg: String, file: &str| {
        let target = extract_target_name(file, dialect);
        let windows = (dialect == Dialect::GnuLike)
            .then(|| target.strip_suffix(".exe"))
            .flatten()
            .filter(|stem| !stem.is_empty());
        std::iter::once(target)
            .chain(windows)
            .map(|target| (FailedStep::Link, pkg.clone(), target.to_owned()))
            .collect::<Vec<_>>()
    };
    let compile = |pkg: String, target: &str| (FailedStep::MissingHeader, pkg, target.to_owned());
    let shared = |pkg: String, target: &str| (FailedStep::Link, pkg, target.to_owned());
    if tail.iter().any(|part| part.is_empty()) {
        return Vec::new();
    }
    match *tail {
        [] | [_] => Vec::new(),
        [pkg, file] => link(pkg.to_owned(), file),
        [scope, name, file] => link(format!("{scope}/{name}"), file),
        _ => {
            let mut candidates = Vec::new();
            if tail[1] == "obj" {
                candidates.push(compile(tail[0].to_owned(), tail[2]));
            }
            if tail.len() >= 5 && tail[2] == "obj" {
                candidates.push(compile(format!("{}/{}", tail[0], tail[1]), tail[3]));
            }
            let loaded = |dir: &str| dir == SHARED_LIBRARY_DIR || dir == PLUGIN_DIR;
            if tail.len() == 4 && loaded(tail[1]) {
                candidates.push(shared(tail[0].to_owned(), tail[2]));
            }
            if tail.len() == 5 && loaded(tail[2]) {
                candidates.push(shared(format!("{}/{}", tail[0], tail[1]), tail[3]));
            }
            candidates
        }
    }
}

// -------------------------------------------------------------
// Tests
// -------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// `names`, each declared in `[dependencies]`.
    fn normal(names: &[&str]) -> Vec<(String, String)> {
        names
            .iter()
            .map(|s| ((*s).to_owned(), "[dependencies]".to_owned()))
            .collect()
    }

    fn deps(package: &[&str], target: &[&str]) -> TargetDepInfo {
        TargetDepInfo {
            package_deps: normal(package).into_iter().collect(),
            target_deps: target.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    // ---- parser ---------------------------------------------------

    #[test]
    fn parses_macos_failed_line() {
        let stderr = r"FAILED: [code=1] /abs/build/dev/packages/mytest/mytest
/usr/bin/c++ ...
";
        let failure = parse_link_failure_candidates(stderr, Dialect::GnuLike)
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(failure.package, "mytest");
        assert_eq!(failure.target, "mytest");
    }

    /// A static-library archive failure emits the wrapped
    /// `lib<name>.a` filename cabin's planner produces.  The parser
    /// must unwrap that exact shape so the workspace-graph lookup
    /// sees `<name>` - the form the user declared in
    /// `[target.<name>]`.
    #[test]
    fn parses_linux_failed_line_with_library_wrapper() {
        let stderr = "FAILED: build/dev/packages/mylib/libmylib.a\n/usr/bin/ar ...\n";
        let failure = parse_link_failure_candidates(stderr, Dialect::GnuLike)
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(failure.package, "mylib");
        assert_eq!(failure.target, "mylib");
    }

    /// A shared library is built in the directory named after its
    /// target, which names the target whatever the file is called.
    #[test]
    fn parses_a_shared_library_failure_by_its_directory() {
        for (line, dialect, package) in [
            (
                "FAILED: build/dev/packages/mylib/.shared/core/libcore.so",
                Dialect::GnuLike,
                "mylib",
            ),
            (
                r"FAILED: build\dev\packages\acme\mylib\.shared\core\core.dll build\dev\packages\acme\mylib\.shared\core\core.lib",
                Dialect::Msvc,
                "acme/mylib",
            ),
            (
                "FAILED: build/dev/packages/mylib/.plugins/core/core.so",
                Dialect::GnuLike,
                "mylib",
            ),
        ] {
            let failures = parse_link_failure_candidates(&format!("{line}\nld ...\n"), dialect);
            let [failure] = failures.as_slice() else {
                panic!("one reading of {line}: {failures:?}");
            };
            assert_eq!(failure.package, package);
            assert_eq!(failure.target, "core");
        }
    }

    /// A Windows build reports backslash-separated paths; the parser
    /// recovers the same identity from `\packages\<package>\<target>`
    /// as it would on POSIX.
    #[test]
    fn parses_windows_failed_line_with_backslashes() {
        let stderr = r"FAILED: build\dev\packages\mytest\mytest.exe
link.exe ...
";
        let failure = parse_link_failure_candidates(stderr, Dialect::Msvc)
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(failure.package, "mytest");
        assert_eq!(failure.target, "mytest");
    }

    /// `--build-dir` may itself contain a `packages` segment
    /// (e.g. `/tmp/packages/out`).  The planner's anchor follows it,
    /// and the parser tries the last anchor first.
    #[test]
    fn anchors_on_last_packages_segment() {
        let stderr = "FAILED: /tmp/packages/out/dev/packages/realpkg/realtarget\nld: ...\n";
        let failure = parse_link_failure_candidates(stderr, Dialect::GnuLike)
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(failure.package, "realpkg");
        assert_eq!(failure.target, "realtarget");
    }

    /// A dot in a target name (`tool.v2`) is not an extension: the
    /// parser unwraps only the dialect's own artifact shapes.
    #[test]
    fn preserves_target_names_with_internal_dots() {
        let stderr = "FAILED: build/dev/packages/mypkg/tool.v2\nld: ...\n";
        let failure = parse_link_failure_candidates(stderr, Dialect::GnuLike)
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(failure.package, "mypkg");
        assert_eq!(failure.target, "tool.v2");
    }

    /// GCC/Clang names outputs `lib<name>.a` (libraries) and `<name>`
    /// (executables; `<name>.exe` for Windows, read second), so an
    /// output that is not `lib<name>.a` is the declared target name
    /// verbatim first, whatever extension-like suffix it ends in.
    #[test]
    fn preserves_target_names_ending_in_non_emitted_extensions() {
        for name in [
            "tool.a",
            "tool.exe",
            "tool.so",
            "plugin.dll",
            "filter.dylib",
            "shim.lib",
        ] {
            let stderr = format!("FAILED: build/dev/packages/mypkg/{name}\nld: ...\n");
            let failure = parse_link_failure_candidates(&stderr, Dialect::GnuLike)
                .into_iter()
                .next()
                .unwrap();
            assert_eq!(failure.package, "mypkg");
            assert_eq!(failure.target, name);
        }
    }

    /// MSVC names outputs `<name>.exe` and `<name>.lib`.  The parser
    /// strips exactly one such wrapper and leaves the GCC/Clang
    /// `lib<name>.a` shape alone, since under MSVC that can only be
    /// a literal target name.
    #[test]
    fn unwraps_msvc_executable_and_library_names() {
        for (file, target) in [
            ("app.exe", "app"),
            ("greet.lib", "greet"),
            ("tool.exe.exe", "tool.exe"),
            ("cfg.lib.exe", "cfg.lib"),
            ("libfoo.a", "libfoo.a"),
        ] {
            let stderr = format!("FAILED: build\\dev\\packages\\mypkg\\{file}\nlink.exe ...\n");
            let failure = parse_link_failure_candidates(&stderr, Dialect::Msvc)
                .into_iter()
                .next()
                .unwrap();
            assert_eq!(failure.package, "mypkg");
            assert_eq!(failure.target, target, "{file}");
        }
    }

    #[test]
    fn no_failed_line_returns_none() {
        assert!(
            parse_link_failure_candidates("ninja: no work to do\n", Dialect::GnuLike).is_empty()
        );
    }

    // ---- diagnose ------------------------------------------------

    fn ninja_link_failure() -> &'static str {
        r"FAILED: [code=1] /abs/build/dev/packages/mytest/mytest
/usr/bin/c++ obj/main.cc.o -o /abs/.../mytest
ld: symbol(s) not found for architecture arm64
"
    }

    #[test]
    fn flags_declared_but_unlinked() {
        let diag = diagnose(ninja_link_failure(), Dialect::GnuLike, |pkg, target| {
            assert_eq!(pkg, "mytest");
            assert_eq!(target, "mytest");
            // User declared `zlib` at the package level but
            // forgot to add it to the binary's `deps =`.
            Some(deps(&["zlib"], &[]))
        })
        .unwrap();
        let LinkDiagnostic::DeclaredButUnlinked {
            package,
            target,
            unlinked,
            step,
        } = diag;
        assert_eq!(package, "mytest");
        assert_eq!(target, "mytest");
        assert_eq!(unlinked, normal(&["zlib"]));
        assert_eq!(step, FailedStep::Link);
    }

    /// A three-component tail is a scoped package's link output: a
    /// bare package writes nothing at that depth.
    #[test]
    fn parses_scoped_failed_line_as_the_scoped_package() {
        let stderr = "FAILED: build/dev/packages/fmtlib/fmt/demo\nld: ...\n";
        let candidates = parse_link_failure_candidates(stderr, Dialect::GnuLike);
        assert_eq!(
            candidates,
            vec![LinkFailure {
                package: "fmtlib/fmt".to_owned(),
                target: "demo".to_owned(),
            }]
        );
    }

    /// A scoped link failure goes to `<scope>/<name>` and the real
    /// target, even when a bare package named like the scope, with a
    /// target named like the package, is planned too: the build
    /// context is planned apart, under its own `packages/` tree.
    #[test]
    fn diagnose_resolves_the_scoped_reading() {
        let stderr = r"FAILED: [code=1] /abs/build/dev/packages/fmtlib/fmt/demo
/usr/bin/c++ obj/main.cc.o -o /abs/.../demo
ld: symbol(s) not found for architecture arm64
";
        let diag = diagnose(stderr, Dialect::GnuLike, |pkg, target| {
            matches!((pkg, target), ("fmtlib/fmt", "demo") | ("fmtlib", "fmt"))
                .then(|| deps(&["zlib"], &[]))
        })
        .unwrap();
        let LinkDiagnostic::DeclaredButUnlinked {
            package, target, ..
        } = diag;
        assert_eq!(package, "fmtlib/fmt");
        assert_eq!(target, "demo");
    }

    /// GCC and Clang name a Windows executable `<name>.exe` too.
    #[test]
    fn diagnose_reads_a_gnu_windows_executable() {
        let stderr = "FAILED: build/x86_64-w64-mingw32/dev/packages/app/app.exe
             x86_64-w64-mingw32-g++ ... -o app.exe
";
        let diag = diagnose(stderr, Dialect::GnuLike, |pkg, target| {
            (pkg == "app" && target == "app").then(|| deps(&["zlib"], &[]))
        })
        .unwrap();
        let LinkDiagnostic::DeclaredButUnlinked { target, .. } = diag;
        assert_eq!(target, "app");
    }

    #[test]
    fn returns_none_when_target_already_links_dep() {
        let diag = diagnose(ninja_link_failure(), Dialect::GnuLike, |_, _| {
            Some(deps(&["zlib"], &["zlib"]))
        });
        assert!(diag.is_none());
    }

    #[test]
    fn returns_none_when_nothing_is_declared() {
        let diag = diagnose(ninja_link_failure(), Dialect::GnuLike, |_, _| {
            Some(deps(&[], &[]))
        });
        assert!(diag.is_none());
    }

    #[test]
    fn returns_none_when_package_lookup_fails() {
        let diag = diagnose(ninja_link_failure(), Dialect::GnuLike, |_, _| None);
        assert!(diag.is_none());
    }

    #[test]
    fn returns_none_on_unparsable_stderr() {
        let diag = diagnose("just some random output\n", Dialect::GnuLike, |_, _| {
            Some(deps(&["zlib"], &[]))
        });
        assert!(diag.is_none());
    }

    #[test]
    fn lists_every_unlinked_dep_when_multiple_declared() {
        for info in [
            deps(&["fmt", "spdlog", "zlib"], &[]),
            deps(&["zlib", "fmt", "png", "spdlog"], &["png"]),
        ] {
            let diag = diagnose(ninja_link_failure(), Dialect::GnuLike, |_, _| {
                Some(info.clone())
            })
            .unwrap();
            let LinkDiagnostic::DeclaredButUnlinked { unlinked, .. } = &diag;
            assert_eq!(unlinked, &normal(&["fmt", "spdlog", "zlib"]));
        }
    }

    // ---- render --------------------------------------------------

    #[test]
    fn render_declared_but_unlinked_names_target_and_dep() {
        let diag = LinkDiagnostic::DeclaredButUnlinked {
            package: "mytest".into(),
            target: "mytest".into(),
            unlinked: normal(&["zlib"]),
            step: FailedStep::Link,
        };
        let out = render(&diag);
        assert!(out.contains("`mytest`"));
        assert!(out.contains("`zlib`"));
        assert!(out.contains("[target.mytest]"));
        assert!(out.contains("deps = [\"zlib\"]"));
    }

    /// Each unlinked dep is named with the table declaring it, so an
    /// activated dev-dependency does not read as a `[dependencies]`
    /// entry.
    #[test]
    fn render_names_the_table_declaring_each_dep() {
        let diag = LinkDiagnostic::DeclaredButUnlinked {
            package: "app".into(),
            target: "app_test".into(),
            unlinked: vec![
                ("gtest".into(), "[dev-dependencies]".into()),
                ("kit".into(), "[dependencies]".into()),
                ("zlib".into(), "[dependencies]".into()),
            ],
            step: FailedStep::Link,
        };
        let out = render(&diag);
        assert!(out.contains("`gtest` in `[dev-dependencies]`"), "{out}");
        assert!(out.contains("`kit`, `zlib` in `[dependencies]`"), "{out}");
        assert!(out.contains("deps = [\"gtest\"]"), "{out}");
    }

    // ---- missing-header compile failures ---------------------------

    fn diagnose_compile(output: &str, dialect: Dialect) -> Option<LinkDiagnostic> {
        diagnose(output, dialect, |pkg, target| {
            (pkg == "app" && target == "app").then(|| deps(&["kit"], &[]))
        })
    }

    /// Clang's wording, with the object under the package's
    /// `obj/<target>/` subdirectory.
    #[test]
    fn flags_a_missing_header_in_a_bare_package_compile() {
        let output = r"FAILED: [code=1] /abs/build/dev/packages/app/obj/app/src/main.cc.o
/usr/bin/c++ -c src/main.cc -o ...
src/main.cc:1:10: fatal error: 'kit.h' file not found
";
        let diag = diagnose_compile(output, Dialect::GnuLike).unwrap();
        assert_eq!(
            diag,
            LinkDiagnostic::DeclaredButUnlinked {
                package: "app".into(),
                target: "app".into(),
                unlinked: normal(&["kit"]),
                step: FailedStep::MissingHeader,
            }
        );
    }

    /// GCC's wording for a C source, in a scoped package's
    /// `obj/<target>/`.
    #[test]
    fn flags_a_missing_header_in_a_scoped_package_compile() {
        let output = r"FAILED: build/dev/packages/acme/app/obj/demo/src/main.c.o
src/main.c:1:10: fatal error: kit.h: No such file or directory
";
        let diag = diagnose(output, Dialect::GnuLike, |pkg, target| {
            (pkg == "acme/app" && target == "demo").then(|| deps(&["kit"], &[]))
        })
        .unwrap();
        let LinkDiagnostic::DeclaredButUnlinked {
            package, target, ..
        } = diag;
        assert_eq!(package, "acme/app");
        assert_eq!(target, "demo");
    }

    /// MSVC's `C1083`, with Windows separators.
    #[test]
    fn flags_a_missing_header_from_msvc() {
        let output = r"FAILED: build\dev\packages\app\obj\app\src\main.cc.obj
src\main.cc(1): fatal error C1083: Cannot open include file: 'kit.h': No such file or directory
";
        assert!(diagnose_compile(output, Dialect::Msvc).is_some());
    }

    /// A source directory named `packages` sits after the planner's
    /// own `/packages/` anchor and must not hide it, whether the
    /// source tail parses as nothing or as a link output.
    #[test]
    fn finds_the_planner_anchor_past_a_source_dir_named_packages() {
        for source in ["src/packages/main.cc.o", "src/packages/net/conn.cc.o"] {
            let output = format!(
                r"FAILED: /b/dev/packages/app/obj/app/{source}
fatal error: 'kit.h' file not found
"
            );
            assert!(
                diagnose_compile(&output, Dialect::GnuLike).is_some(),
                "{source}"
            );
        }
    }

    /// A package named `packages` sits right after the planner's own
    /// anchor component.
    #[test]
    fn reads_a_package_named_packages() {
        let output = r"FAILED: /b/dev/packages/packages/obj/app/src/main.cc.o
fatal error: 'kit.h' file not found
";
        let diag = diagnose(output, Dialect::GnuLike, |pkg, target| {
            (pkg == "packages" && target == "app").then(|| deps(&["kit"], &[]))
        });
        assert!(diag.is_some());
    }

    /// Any other compile error is the user's code: no hint, even with
    /// an unlisted dep.
    #[test]
    fn ignores_compile_failures_that_are_not_a_missing_header() {
        let output = r"FAILED: /b/dev/packages/app/obj/app/src/main.cc.o
src/main.cc:3:1: error: expected ';' after expression
";
        assert!(diagnose_compile(output, Dialect::GnuLike).is_none());
        let msvc = r"FAILED: build\dev\packages\app\obj\app\src\main.cc.obj
src\main.cc(1): fatal error C1083: Cannot open source file: 'gen.cc': No such file or directory
";
        assert!(diagnose_compile(msvc, Dialect::Msvc).is_none());
    }

    /// In a parallel build a missing header reported by a later
    /// failure says nothing about the first failed action.
    #[test]
    fn ignores_a_missing_header_from_another_failed_action() {
        let output = r"FAILED: /b/dev/packages/app/obj/app/src/main.cc.o
src/main.cc:3:1: error: expected ';' after expression
FAILED: /b/dev/packages/other/obj/other/src/lib.cc.o
src/lib.cc:1:10: fatal error: 'kit.h' file not found
";
        assert!(diagnose_compile(output, Dialect::GnuLike).is_none());
    }

    #[test]
    fn render_missing_header_points_at_the_include_path() {
        let diag = LinkDiagnostic::DeclaredButUnlinked {
            package: "app".into(),
            target: "app".into(),
            unlinked: normal(&["kit"]),
            step: FailedStep::MissingHeader,
        };
        let out = render(&diag);
        assert!(out.contains("does not list it in `deps`"));
        assert!(out.contains("include path"));
        assert!(out.contains("deps = [\"kit\"]"));
    }
}
