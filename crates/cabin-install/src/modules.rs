//! Resolve a library's public modules after the native build.
//! Only planned inputs can become installation sources. A compiler
//! report is evidence about names and prerequisites, never a copy list.

use std::path::Path;

use cabin_build::{BuildAction, CompileAction, LibraryExport, ModuleExport};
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
    pub compiler: (&'static str, u8),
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

/// A missing source entry can indicate a truncated or placeholder
/// depfile. Such a list cannot justify copying only public inputs.
fn check_depfile(
    name: &str,
    depfile: &Path,
    classify: impl Fn(&Path) -> Result<Input, Error>,
) -> Result<(), Error> {
    let mut dependencies = io_at(depfile, cabin_ninja::depfile::read_prerequisites(depfile))?;
    // Cabin's own option names this empty file, and no input of the package
    // is listed by a bare name.
    dependencies.retain(|dependency| dependency != cabin_build::layout::EMPTY_HEADER.as_bytes());
    let mut observed = Vec::with_capacity(dependencies.len());
    for dependency in &dependencies {
        let text = std::str::from_utf8(dependency)
            .map_err(|_| refused(name, "a header path is not UTF-8"))?;
        observed.push(classify(Path::new(text))?);
    }
    requirements::check_inputs(&observed).map_err(|missing| {
        let reason = match missing {
            requirements::Missing::Source => format!(
                "the scan dependency list `{}` omits its source",
                depfile.display()
            ),
            requirements::Missing::Private(i) => format!(
                "`{}` is a private input, put it in a public include directory under a header \
                 name such as `.h` or `.hpp`",
                String::from_utf8_lossy(&dependencies[i])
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
        public: impl Fn(&Path) -> bool,
    ) -> Result<(), Error> {
        let path = scan
            .depfile
            .as_ref()
            .ok_or_else(|| refused(name, "missing scan depfile"))?;
        let source_path = scan.source.as_std_path();
        let planned = io_at(source_path, cabin_fs::canonicalize(source_path))?;
        check_depfile(name, path.as_std_path(), |path| {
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
            self.check_headers(name, entry.scan, roots, entry.provider, public)?;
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
            let includes = files.module_headers(name, Some(binding.entry), export, &roots)?;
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
            library.includes = files.module_headers(library.name, None, library.export, &roots)?;
        }
    }
    Ok(libraries)
}

#[cfg(test)]
mod tests {
    use assert_fs::prelude::*;

    use super::links::{File, Link, link};
    use super::requirements::{Field, Input, object_macro, representable};

    #[test]
    fn a_depfile_must_name_its_source() {
        let dir = assert_fs::TempDir::new().unwrap();
        let file = dir.child("unit.d");
        let classify = |path: &std::path::Path| {
            Ok(if path == std::path::Path::new("api.cppm") {
                Input::Source
            } else {
                Input::Header
            })
        };
        for data in ["unit.ddi:\n", "unit.ddi: detail.h\n"] {
            file.write_str(data).unwrap();
            let error = super::check_depfile("api", file.path(), classify).unwrap_err();
            assert!(error.to_string().contains("omits its source"));
        }
        file.write_str("unit.ddi: detail.h api.cppm\n").unwrap();
        super::check_depfile("api", file.path(), classify).unwrap();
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
