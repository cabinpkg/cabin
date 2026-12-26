//! Resolve a library's public modules after the native build.
//! Only planned inputs can become installation sources. A compiler
//! report is evidence about names and prerequisites, never a copy list.

use std::path::{Path, PathBuf};

use cabin_build::{BuildAction, CompileAction, LibraryExport, ModuleExport, ModuleFormat};
use cabin_core::CxxStandard;
use camino::Utf8Path;
use vstd::prelude::verus_verify;

use self::requirements::Input;
pub use self::requirements::listed;
use crate::library::{Files, place};
use crate::metadata::Library;
use crate::{Error, io_at};

#[verus_verify]
pub(crate) mod links;
#[verus_verify]
pub(crate) mod requirements;

#[verus_verify]
pub(crate) struct Interface {
    pub name: String,
    pub path: String,
    pub options: Vec<String>,
    pub includes: Vec<String>,
    pub standard: CxxStandard,
    pub compiler: ModuleFormat,
}

fn refused(name: &str, reason: impl Into<String>) -> Error {
    Error::Module {
        name: name.to_owned(),
        reason: reason.into(),
    }
}

fn check_links(root: &Path, file: &Path) -> Result<(), Error> {
    for path in file.ancestors() {
        if io_at(path, path.symlink_metadata())?.is_symlink() {
            return Err(Error::Link(path.to_owned()));
        }
        if path == root {
            break;
        }
    }
    Ok(())
}

// `Utf8Path::iter` yields path components, folding redundant separators
// and internal dots. Use one spelling per destination in ownership records.
fn normalized(relative: &Utf8Path) -> String {
    relative
        .iter()
        .filter(|part| *part != ".")
        .collect::<Vec<_>>()
        .join("/")
}

struct HeaderRoots<'a> {
    project: &'a [(&'a Path, String)],
    sdk: Vec<(&'a Path, String)>,
}

/// Only headers may come from other packages. Preserve the directories
/// an include traverses, even across adjacent public search paths.
fn location(
    name: &str,
    provider: Option<&ModuleExport>,
    file: &Utf8Path,
    headers: Option<&HeaderRoots<'_>>,
) -> Result<String, Error> {
    let matching = |(root, label)| {
        let relative = file.strip_prefix(root).ok()?;
        Some((Path::components(root).count(), (root, label, relative)))
    };
    let local = headers
        .into_iter()
        .flat_map(|h| h.project)
        .map(|(root, label)| (*root, label.as_str()))
        .chain(provider.into_iter().flat_map(|p| {
            [
                (p.source_root.as_std_path(), "source"),
                (p.generated_root.as_std_path(), "generated"),
            ]
        }))
        .filter_map(matching)
        .collect::<Vec<_>>();
    let sdk = headers
        .into_iter()
        .flat_map(|h| &h.sdk)
        .map(|(root, label)| (*root, label.as_str()))
        .filter_map(matching)
        .collect::<Vec<_>>();
    let Some(&(root, kind, relative)) = requirements::root(&local, &sdk) else {
        return Err(refused(
            name,
            format!("`{file}` is outside the package and generated directories"),
        ));
    };
    let owner = provider.map(|p| p.target.replace(':', "/"));
    let destination = requirements::destination(
        owner.as_deref(),
        kind,
        &normalized(relative),
        cabin_fs::path::is_safe_relative_path(relative.as_std_path()),
        headers.is_none(),
    )
    .ok_or_else(|| {
        refused(
            name,
            format!("CMake cannot map the relative path `{relative}`"),
        )
    })?;
    check_links(root, file.as_std_path())?;
    Ok(destination)
}

/// Runs a scan again without Ninja and has it write its inputs to the
/// file. Ninja deletes the depfile of `clang-cl`, and its record of what
/// `cl` prints leaves out every path that names `Program Files`.
pub type Rescan<'a> = &'a dyn Fn(&CompileAction, &Utf8Path) -> std::io::Result<()>;

/// What `cl /sourceDependencies` writes.
#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SourceDependencies {
    data: Dependencies,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Dependencies {
    source: PathBuf,
    includes: Vec<PathBuf>,
}

/// `cl` lists its inputs in lower case. Give those below one of `roots`
/// that root's spelling, by which a link inside it is found. Verus models
/// neither path components nor Unicode case: this assumes that `cl` folds
/// case as Rust does. If it does not, a link that leads out of the package
/// is missed, and its target passes for a system header. Without a link
/// the canonical path decides. The installation test on Windows has `cl`
/// name a header behind such a link, with ASCII names only.
fn respelled<'a>(path: PathBuf, mut roots: impl Iterator<Item = &'a Path>) -> PathBuf {
    let lower = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
    let folded = lower(&path);
    roots
        .find_map(|root| Some(root.join(folded.strip_prefix(lower(root)).ok()?)))
        .unwrap_or(path)
}

/// The files a scan read, its source among them. They come from another
/// process through a file, so no proof covers that the list is complete:
/// the installation test on Windows has `cl` and `clang-cl` report a
/// private header.
fn scan_inputs(
    name: &str,
    scan: &CompileAction,
    roots: &HeaderRoots<'_>,
    rescan: Rescan<'_>,
) -> Result<Vec<PathBuf>, Error> {
    let depfile = scan
        .depfile
        .as_ref()
        .ok_or_else(|| refused(name, "missing scan depfile"))?;
    let format = scan.modules.as_ref().map(|modules| modules.format);
    if matches!(format, Some(ModuleFormat::Msvc | ModuleFormat::ClangCl)) {
        rescan(scan, depfile)
            .map_err(|error| refused(name, format!("cannot list the files it reads: {error}")))?;
    }
    let depfile = depfile.as_std_path();
    if matches!(format, Some(ModuleFormat::Msvc)) {
        let text = io_at(depfile, std::fs::read(depfile))?;
        let read: SourceDependencies = io_at(
            depfile,
            serde_json::from_slice(&text).map_err(std::io::Error::from),
        )?;
        let args = &scan.arguments;
        let dirs = args.include_dirs.iter().chain(&args.system_include_dirs);
        let inputs = std::iter::once(read.data.source).chain(read.data.includes);
        return Ok(inputs
            .map(|input| {
                let dirs = dirs.clone().map(|dir| dir.as_std_path());
                respelled(
                    input,
                    roots.project.iter().map(|(root, _)| *root).chain(dirs),
                )
            })
            .collect());
    }
    let mut inputs = io_at(depfile, cabin_ninja::depfile::read_prerequisites(depfile))?;
    // Cabin's own option names this empty file, and no input of the package
    // is listed by a bare name.
    inputs.retain(|input| input != cabin_build::layout::EMPTY_HEADER.as_bytes());
    let text = inputs.into_iter().map(String::from_utf8);
    text.map(|text| text.map(PathBuf::from))
        .collect::<Result<_, _>>()
        .map_err(|_| refused(name, "a header path is not UTF-8"))
}

/// A missing source entry can indicate a truncated or placeholder
/// depfile. Such a list cannot justify copying only public inputs.
fn check_inputs(
    name: &str,
    source: &Utf8Path,
    inputs: &[PathBuf],
    classify: impl Fn(&Path) -> Result<Input, Error>,
) -> Result<(), Error> {
    let observed = inputs
        .iter()
        .map(|input| classify(input))
        .collect::<Result<Vec<_>, _>>()?;
    requirements::check_inputs(&observed).map_err(|missing| {
        let reason = match missing {
            requirements::Missing::Source => {
                format!("the dependency list of the scan of `{source}` omits its source")
            }
            requirements::Missing::Private(i) => format!(
                "`{}` is a private input, put it in a public include directory under a header \
                 name such as `.h` or `.hpp`",
                inputs[i].display()
            ),
        };
        refused(name, reason)
    })
}

impl Files {
    /// Check the scan against the enumerated public headers. A link can
    /// lead outside the package, so classify both the reported path and
    /// the file it names.
    fn check_headers(
        &self,
        name: &str,
        scan: &CompileAction,
        roots: &HeaderRoots<'_>,
        provider: &ModuleExport,
        rescan: Rescan<'_>,
        public: impl Fn(&Path) -> bool,
    ) -> Result<(), Error> {
        let inputs = scan_inputs(name, scan, roots, rescan)?;
        let source_path = scan.source.as_std_path();
        let planned = io_at(source_path, cabin_fs::canonicalize(source_path))?;
        check_inputs(name, &scan.source, &inputs, |path| {
            let input = io_at(path, cabin_fs::canonicalize(path))?;
            let under = |root: &Path| path.starts_with(root) || input.starts_with(root);
            let header = self.headers.get(path).or_else(|| self.headers.get(&input));
            let kind = requirements::classify(
                input == planned,
                header.is_some_and(|from| public(from)),
                &requirements::LocalRoots {
                    package: roots.project.iter().any(|(root, _)| under(root)),
                    generated: under(provider.generated_root.as_std_path()),
                    include: scan
                        .arguments
                        .include_dirs
                        .iter()
                        .chain(&scan.arguments.system_include_dirs)
                        .any(|dir| under(dir.as_std_path())),
                },
            );
            // A private link to a public header would be missing after
            // relocation, even though its canonical target is installed.
            if matches!(kind, Input::Header)
                && let Some((root, _)) = roots
                    .project
                    .iter()
                    .find(|(root, _)| path.starts_with(root))
            {
                check_links(root, path)?;
            }
            Ok(kind)
        })
    }

    /// A different configuration can take another include branch.
    /// Mirror every public header under the requested search directories.
    /// Reuse the same layout for direct includes and for BMI builds, each
    /// with its own search order.
    fn module_headers(
        &mut self,
        name: &str,
        entry: Option<&requirements::Candidate<'_>>,
        export: &LibraryExport,
        roots: &HeaderRoots<'_>,
        rescan: Rescan<'_>,
    ) -> Result<Vec<String>, Error> {
        let dirs: Vec<_> = match entry {
            Some(entry) => entry
                .scan
                .arguments
                .include_dirs
                .iter()
                .chain(&entry.scan.arguments.system_include_dirs)
                .collect(),
            None => export.include_dirs.iter().collect(),
        };
        let public = |from: &Path| {
            let declared: Vec<_> = export
                .include_dirs
                .iter()
                .map(|dir| from.starts_with(dir))
                .collect();
            let searched: Vec<_> = dirs.iter().map(|dir| from.starts_with(dir)).collect();
            requirements::exposed(&declared, &searched)
        };
        if let Some(entry) = entry {
            self.check_headers(name, entry.scan, roots, entry.provider, rescan, public)?;
        }
        let mut includes = vec![None; dirs.len()];
        for header in self.headers.iter().filter(|header| public(header)) {
            let file = Utf8Path::from_path(header).ok_or_else(|| Error::NotUtf8(header.clone()))?;
            let to = location(name, entry.map(|e| e.provider), file, Some(roots))?;
            // A header reached both by name and relative to the source
            // must be one file for #pragma once.
            for (slot, dir) in includes.iter_mut().zip(&dirs) {
                if let Ok(suffix) = file.strip_prefix(dir) {
                    let base = to
                        .strip_suffix(normalized(suffix).as_str())
                        .and_then(|base| base.strip_suffix('/'))
                        .map(str::to_owned);
                    if !requirements::include_base(slot, base) {
                        return Err(refused(
                            name,
                            format!("cannot preserve the include layout of `{dir}`"),
                        ));
                    }
                }
            }
            place(&mut self.paths, to, header)?;
        }
        Ok(requirements::include_order(includes))
    }
}

/// Resolve each exported table against this build's scan actions.
/// `roots` pairs every package directory and the build root with
/// distinct, safe install-relative paths for dependency headers. `files`
/// already contains the libraries and the enumerated public headers.
///
/// # Errors
/// If an input is missing, private, unsafe or cannot be described to `CMake`.
pub fn collect<'a>(
    exports: Vec<(&'a str, &'a LibraryExport)>,
    actions: &[BuildAction],
    roots: &[(&Path, String)],
    files: &mut Files,
    rescan: Rescan<'_>,
) -> Result<Vec<Library<'a>>, Error> {
    // Use the same SDK identities for all providers, regardless of the
    // order in which a particular source searches those directories.
    let roots = HeaderRoots {
        project: roots,
        sdk: exports
            .iter()
            .flat_map(|(_, export)| &export.include_dirs)
            .enumerate()
            .map(|(i, dir)| (dir.as_std_path(), format!("external/{i}")))
            .collect(),
    };
    let mut libraries = Vec::with_capacity(exports.len());
    for (target, export) in exports {
        let mut library = Library::new(target, export);
        let mut candidates = Vec::new();
        for provider in &export.modules {
            let Some(modules) = cabin_ninja::read_modules(&provider.table, &provider.target)?
            else {
                return Err(refused(
                    &provider.target,
                    "missing or mismatched collation result",
                ));
            };
            for module in modules {
                let (entry, report) =
                    requirements::candidate(provider, module, actions).map_err(|name| {
                        refused(&name, "no matching scan in the library's build plan")
                    })?;
                let public = entry.module.is_interface(report)?;
                requirements::include(&mut candidates, entry, public)
                    .map_err(|name| refused(&name, "scan does not match the declared module"))?;
            }
        }
        let bindings = requirements::select(target, &export.defines, &candidates)
            .map_err(|(name, reason)| refused(name, reason))?;
        for binding in bindings {
            let scan = binding.entry.scan;
            let provider = binding.entry.provider;
            let name = &binding.entry.module.name;
            let path = location(name, Some(provider), &scan.source, None)?;
            let includes =
                files.module_headers(name, Some(binding.entry), export, &roots, rescan)?;
            place(&mut files.paths, path.clone(), scan.source.as_std_path())?;
            library.modules.push(Interface {
                name: name.clone(),
                path,
                options: requirements::options(&scan.arguments),
                includes,
                standard: binding.standard,
                compiler: binding.compiler,
            });
        }
        libraries.push(library);
    }
    // A consumer can link several targets. Preserve one file identity
    // for each direct header across all of their search paths.
    if requirements::compiler(&libraries).is_some() {
        for library in &mut libraries {
            library.includes =
                files.module_headers(library.name, None, library.export, &roots, rescan)?;
        }
    }
    Ok(libraries)
}

#[cfg(test)]
mod tests {
    use super::links::{File, Link, link};
    use super::requirements::{Field, Input, object_macro, representable};

    #[test]
    fn a_path_in_lower_case_takes_the_spelling_of_its_root() {
        let roots = ["/Users/o'x/Pkg", "/sdk"].map(std::path::Path::new);
        let respelled = |path: &str| super::respelled(path.into(), roots.into_iter());
        let inside = respelled("/users/o'x/pkg/src/a.hpp");
        assert_eq!(inside, std::path::Path::new("/Users/o'x/Pkg/src/a.hpp"));
        let beside = "/users/o'x/pkg2/a.hpp";
        assert_eq!(respelled(beside), std::path::Path::new(beside));
    }

    #[test]
    fn the_inputs_of_a_scan_must_name_its_source() {
        let check = |inputs: &[&str]| {
            let inputs: Vec<_> = inputs.iter().map(std::path::PathBuf::from).collect();
            super::check_inputs("api", "api.cppm".into(), &inputs, |path| {
                Ok(if path == std::path::Path::new("api.cppm") {
                    Input::Source
                } else {
                    Input::Header
                })
            })
        };
        for inputs in [&[][..], &["detail.h"]] {
            let error = check(inputs).unwrap_err();
            assert!(error.to_string().contains("omits its source"));
        }
        check(&["detail.h", "api.cppm"]).unwrap();
    }

    #[test]
    fn a_shared_archive_keeps_only_common_link_dependencies() {
        let file = |path, target| File {
            path,
            target,
            modular: target == 0,
            links_cxx: target == 0,
        };
        let paths = [
            file("module", 0),
            file("base", 0),
            file("private", 0),
            file("support", 0),
            file("base", 1),
            file("support", 1),
        ];
        let mut pending = false;
        let Link::Declare { id, cxx, after } = link(&paths, "base", 0, 2, false, &mut pending)
        else {
            panic!("expected an imported archive");
        };
        assert_eq!(id, Some(1));
        assert!(!cxx);
        assert_eq!(after, [3]);
        assert!(matches!(
            link(&paths, "base", 1, 2, false, &mut pending),
            Link::Reuse(1)
        ));
    }

    #[test]
    fn definitions_and_file_mappings_have_different_delimiters() {
        assert!(representable("nested dir/a.cppm", Field::Mapping));
        assert!(!representable("a\u{7f}.cppm", Field::Mapping));
        assert!(!representable("café.cppm", Field::Mapping));
        assert!(!representable("a,b.cppm", Field::Mapping));
        assert!(!representable("a=b.cppm", Field::Mapping));
        assert!(!representable("a$<CONFIG>.cppm", Field::Mapping));
        assert!(!representable("a;extra.cppm", Field::Mapping));
        assert!(representable("VALUE=(1,2)", Field::Definition));
        assert!(!representable("DIR=/producer", Field::Definition));
        assert!(representable("sdk,v=1", Field::Directory));
        assert!(!representable("sdk;1", Field::Directory));
        assert!(object_macro("VALUE=(1,2)"));
        assert!(object_macro("NDEBUG"));
        assert!(!object_macro("VALUE(x)=x"));
    }
}
