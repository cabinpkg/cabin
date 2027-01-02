//! Steps of planning one target: settings that its compiler does not
//! support, the `std` modules, precompiled headers and header units.
//!
//! Outside Verus: the steps ask the compiler through the request's probes,
//! look for files and format messages. The actions they add go through
//! [`Plan`], and `fulfills` beside it says what the proofs leave open. The
//! objects that MSVC writes with a precompiled header and with header units
//! go to the archive or link directly, which
//! `msvc_links_the_object_its_precompiled_header_compiles_to` and
//! `msvc_links_the_object_of_each_header_unit_and_gets_the_file_of_a_system_header`
//! test.

use std::collections::HashMap;

use cabin_core::{
    CompilerIdentity, CompilerKind, CxxStandard, LanguageStandard, SourceLanguage,
    StandardFlagConflict, Target,
};
use cabin_driver::lower::{module_standard, probe_argv};
use cabin_driver::std_module::StdModule;
use cabin_driver::{CompileAction, Dialect, ModuleFormat, PchFormat, PrecompiledHeader};
use camino::{Utf8Path, Utf8PathBuf};

use super::lowering::depfile_path;
use super::plan::Plan;
use super::{
    PlanRequest, PreparedSource, TargetId, format_target_id, header_units, sources, std_module,
};
use crate::PchNote;
use crate::error::{BuildError, PlannedStandardError};
use crate::forced_includes::forces_include;
use crate::graph::StandardViolation;

/// Each set of flags that compiles of one language in a target share, with
/// the header precompiled for it.
pub(super) type Precompiled = Vec<(CompileAction, Box<PrecompiledHeader>)>;

/// A target that the plan is building, and the directories of its files.
pub(super) struct Site<'a> {
    pub(super) req: &'a PlanRequest<'a>,
    pub(super) id: &'a TargetId,
    pub(super) target: &'a Target,
    pub(super) manifest_dir: &'a Utf8Path,
    /// Where the package's build script writes.
    pub(super) out_dir: &'a Utf8Path,
    /// Where the target's own files go.
    pub(super) build_dir: &'a Utf8Path,
    pub(super) profile_dir: &'a Utf8Path,
}

impl Site<'_> {
    /// How a message names the target.
    fn name(&self) -> String {
        format_target_id(self.id, self.req.graph)
    }

    /// A file that belongs to the target and not to one of its sources.
    /// `+` is outside the target-name grammar, so no object directory has
    /// this name.
    pub(super) fn collated(&self, file: &str) -> Utf8PathBuf {
        self.build_dir
            .join(crate::layout::OBJECT_DIR)
            .join(format!("{}+{file}", self.target.name))
    }

    pub(super) fn modules_unsupported(&self, reason: &str) -> BuildError {
        BuildError::ModulesUnsupported {
            target: self.name(),
            reason: reason.to_owned(),
        }
    }

    /// The settings of the compile of `ps` under `standard` that the compiler
    /// does not support, and the `conflicts`, flags that select a standard
    /// themselves.
    ///
    /// These fail the plan only if the compile requests the `std` modules
    /// ([`std_module::validate`]): `cabin check` drops compiles of
    /// dependencies after planning, and a dropped compile must not stop the
    /// command.  If any stay, `validate_planned_standards` or, for a compile
    /// database alone, `validate_compile_standards` refuses the plan before
    /// anything is written.
    pub(super) fn compile_violations(
        &self,
        ps: &PreparedSource,
        standard: LanguageStandard,
        gnu_extensions: bool,
        conflicts: &[StandardFlagConflict],
    ) -> Vec<StandardViolation> {
        let req = self.req;
        let mut errors = Vec::new();
        // The language comes first: another standard cannot make this driver
        // compile Objective-C.
        if sources::unsupported_objective_c(&ps.abs_source, req.dialect) {
            errors.push(PlannedStandardError::ObjectiveCUnsupported {
                target: self.name(),
                path: ps.abs_source.clone(),
            });
        }
        if req.dialect == Dialect::Msvc {
            // A standard without a stable `/std:` flag cannot be lowered, and
            // a compiler without the one of C++23 warns and compiles as C++14.
            let cxx23 = CxxStandard::Cxx23;
            let without_cxx23 = req
                .cxx_identity
                .is_some_and(|cxx| !cabin_core::cxx_standard_capability(cxx, cxx23).supported);
            if standard.msvc_spelling().is_none()
                || standard == LanguageStandard::Cxx(cxx23) && without_cxx23
            {
                errors.push(PlannedStandardError::StandardUnsupportedOnMsvcDialect {
                    target: self.name(),
                    language: ps.language.human_label(),
                    standard: standard.as_str(),
                });
            }
            // `cl.exe` has no GNU dialect mode, and `gnu-extensions` must
            // never be silently ignored.
            if gnu_extensions {
                errors.push(
                    PlannedStandardError::GnuExtensionsUnsupportedOnMsvcDialect {
                        target: self.name(),
                    },
                );
            }
        }
        // A conflict covers the compiles of its language in its target, or in
        // the whole package when it names none.
        let covers = |conflict: &&StandardFlagConflict| {
            let target = conflict.target.as_deref();
            conflict.language == ps.language && target.is_none_or(|t| t == self.id.1)
        };
        let conflicts = conflicts.iter().filter(covers).cloned();
        errors.extend(
            conflicts.map(|found| PlannedStandardError::StandardFlagConflict(Box::new(found))),
        );
        errors
            .into_iter()
            .map(|error| StandardViolation {
                object: ps.object.clone(),
                error,
            })
            .collect()
    }

    /// Plan `std` and `std.compat` as the drafted compile, the first of the
    /// target that can import them, reads them. `found` holds what the
    /// compiler answered to each probe command.
    pub(super) fn standard_modules(
        &self,
        standard: LanguageStandard,
        plan: &mut Plan<'_>,
        dependencies: &mut Vec<(Utf8PathBuf, bool)>,
        found: &mut HashMap<Vec<String>, StdModule>,
    ) -> Result<std_module::Objects, BuildError> {
        let req = self.req;
        let support = req.modules.as_ref().map_err(|reason| {
            self.modules_unsupported(&format!(
                "{reason}. `import-std` needs GCC 15 or later, MSVC of Visual Studio \
                 2022 17.8 or later, or LLVM Clang 18.1.2 or later (not Apple Clang) \
                 with matching libc++ and `clang-scan-deps` installed beside the compiler",
            ))
        })?;
        let shared = cabin_driver::std_module::settings(
            req.dialect,
            plan.compile().clone(),
            req.dialect == Dialect::GnuLike && req.platform.os != "windows",
        );
        let command = probe_argv(req.dialect, &shared).ok_or_else(|| {
            self.modules_unsupported("the compiler has no flag for this C++ mode")
        })?;
        let provider = if let Some(known) = found.get(&command) {
            known.clone()
        } else {
            let provider = (req.probes.std_module)(support.format, &shared, self.profile_dir)
                .map_err(|e| self.modules_unsupported(&e))?;
            found.insert(command, provider.clone());
            provider
        };
        let compile_as = |module: &str, source: Utf8PathBuf| {
            let object = crate::layout::std_module_object(
                self.profile_dir,
                req.build_context,
                req.dialect,
                &provider.identity,
                module,
            );
            let depfile = depfile_path(&object);
            cabin_driver::std_module::compile(
                source,
                &provider.system_include_dirs,
                shared.clone(),
                object,
                depfile,
            )
        };
        let std = compile_as("std", provider.source.clone());
        let compat = compile_as("std.compat", provider.compat_source.clone());
        let objects = std_module::Objects {
            std: std.object.clone(),
            compat: compat.object.clone(),
        };
        let standard = module_standard(standard, plan.common().gnu_extensions);
        plan.standard_module(dependencies, support, std, compat, standard)
            .map_err(|path| BuildError::ModuleMapPath { path })?;
        Ok(objects)
    }

    /// Have the drafted compile of `ps` read the header that the target
    /// declares for its language, precompiled with the flags of that compile.
    /// The note says why a compile reads none. There is no note under
    /// `--no-pch`, for a target that declares no header for the language, or
    /// for an excluded source.
    pub(super) fn read_header(
        &self,
        ps: &PreparedSource,
        modular: bool,
        plan: &mut Plan<'_>,
        precompiled: &mut Precompiled,
        objects: &mut Vec<Utf8PathBuf>,
    ) -> Result<Option<PchNote>, BuildError> {
        let req = self.req;
        let (Some(header), Some(formats)) = (self.target.pch.header(ps.language), &req.pch) else {
            return Ok(None);
        };
        if ps.pch_excluded {
            return Ok(None);
        }
        let format = formats.iter().find(|(of, _)| *of == ps.language);
        let readable = match (sources::objective_c_pch_reason(&ps.abs_source), format) {
            (Some(reason), _) => Err(reason),
            (None, None) => Err("Cabin does not know how its compiler precompiles a header"),
            (None, Some((_, PchFormat::Gcc))) if modular => {
                Err("GCC reads no precompiled header in a compile that uses C++ modules")
            }
            // Nothing comes ahead of a module's declaration.
            (None, Some(_)) if ps.importable => Err("it is a C++ module interface"),
            (None, Some((_, format))) => Ok(*format),
        };
        let format = match readable {
            Ok(format) => format,
            Err(reason) => {
                return Ok(Some(PchNote {
                    target: self.name(),
                    language: ps.language,
                    header: header.clone(),
                    source: Some(ps.abs_source.clone()),
                    reason,
                }));
            }
        };
        // A forced include would land ahead of the header in the precompile
        // and after it everywhere else.
        let refused = |flag: &&String| match req.dialect {
            Dialect::GnuLike => forces_include(flag),
            Dialect::Msvc => ["/FI", "/Yc", "/Yu", "/Fp", "-FI", "-Yc", "-Yu", "-Fp"]
                .iter()
                .any(|p| flag.starts_with(p)),
        };
        let arguments = &plan.compile().arguments;
        let mut flags = arguments
            .provider_flags
            .iter()
            .chain(&arguments.extra_flags);
        if let Some(flag) = flags.find(refused) {
            return Err(BuildError::PchFlagConflict {
                target: self.name(),
                flag: flag.clone(),
            });
        }
        // What GCC preprocesses names the `.gch` and holds none of it, so a
        // cache that keys a compile on that text would reuse an object
        // compiled against a header that has since changed.  ccache reads the
        // file named there.
        let ccache = req
            .compiler_wrapper
            .is_some_and(|wrapper| wrapper.kind.as_key() == "ccache");
        if format == PchFormat::Gcc && !ccache {
            plan.drop_wrapper();
        }
        let key = CompileAction {
            source: Utf8PathBuf::new(),
            object: Utf8PathBuf::new(),
            depfile: None,
            description: String::new(),
            ..plan.compile().clone()
        };
        let pch = if let Some((_, pch)) = precompiled.iter().find(|(flags, _)| *flags == key) {
            pch.clone()
        } else {
            let tag = match ps.language {
                SourceLanguage::C => "c-pch",
                SourceLanguage::Cxx => "cxx-pch",
            };
            let of_language =
                |(flags, _): &&(CompileAction, _)| flags.standard.language() == ps.language;
            let dir = match precompiled.iter().filter(of_language).count() {
                0 => self.collated(tag),
                n => self.collated(&format!("{tag}-{}", n + 1)),
            };
            let (action, pch) = precompile(&key, format, self.manifest_dir.join(header), &dir, req);
            // MSVC's precompile writes the object that carries what the
            // header defines.
            if format == PchFormat::Msvc {
                objects.push(action.object.clone());
            }
            plan.precompile(action, pch.clone());
            precompiled.push((key, pch.clone()));
            pch
        };
        plan.read_header(pch);
        Ok(None)
    }

    /// A note for each header that the target declares and none of its
    /// compiles reads, except under `--no-pch`. `notes` says why single
    /// sources do not.
    pub(super) fn unused_headers(
        &self,
        prepared: &[PreparedSource],
        precompiled: &Precompiled,
        notes: &[PchNote],
    ) -> Vec<PchNote> {
        if self.req.pch.is_none() {
            return Vec::new();
        }
        let target = self.name();
        [SourceLanguage::C, SourceLanguage::Cxx]
            .into_iter()
            .filter_map(|language| {
                let header = self.target.pch.header(language)?;
                if precompiled
                    .iter()
                    .any(|(flags, _)| flags.standard.language() == language)
                {
                    return None;
                }
                let mut sources = prepared.iter().filter(|ps| ps.language == language);
                let reason = if sources.clone().next().is_none() {
                    "the target has no source in that language"
                } else if sources.all(|ps| ps.pch_excluded) {
                    "each of its sources in that language is in `pch-exclude`"
                } else {
                    notes
                        .iter()
                        .find(|note| note.target == target && note.language == language)
                        .map_or("no source reads it", |note| note.reason)
                };
                Some(PchNote {
                    target: target.clone(),
                    language,
                    header: header.clone(),
                    source: None,
                    reason,
                })
            })
            .collect()
    }

    /// Plan the header units that the drafted compile of `ps` reaches, and
    /// have it import them. `searched` holds where the compiler searches
    /// with the settings of each header-unit directory.
    pub(super) fn header_units(
        &self,
        ps: &PreparedSource,
        compiler: &CompilerIdentity,
        plan: &mut Plan<'_>,
        objects: &mut Vec<Utf8PathBuf>,
        searched: &mut HashMap<Utf8PathBuf, Vec<Utf8PathBuf>>,
    ) -> Result<(), BuildError> {
        let req = self.req;
        // A standard without a flag is a violation (`compile_violations`).
        let Some(command) = probe_argv(req.dialect, plan.compile()) else {
            return Ok(());
        };
        let template = header_units::configuration(plan.compile().clone(), compiler);
        let dir = header_units::directory(
            self.build_dir,
            compiler,
            &command,
            &template,
            &req.graph.packages[self.id.0].package.targets,
        );
        let (format, name, reason) = match compiler.kind {
            CompilerKind::Gcc => (
                ModuleFormat::Gcc,
                "GCC",
                "it reads only ASCII characters other than a blank and `?` there; choose a build directory and file names with only those",
            ),
            CompilerKind::Msvc => (
                ModuleFormat::Msvc,
                "MSVC",
                "`=` separates a header from its unit; choose a build directory and header path without `=`",
            ),
            _ => (
                ModuleFormat::Clang,
                "Clang",
                "`=` separates a module name from its path; choose a build directory and header name without `=`",
            ),
        };
        if format != ModuleFormat::Clang && !searched.contains_key(&dir) {
            searched.insert(dir.clone(), (req.probes.include_dirs)(format, &command));
        }
        let dirs = searched.get(&dir).map_or(&[][..], Vec::as_slice);
        let refused = |path| BuildError::HeaderUnitPath {
            path,
            compiler: name,
            reason,
        };
        let inputs =
            |imports: &[String]| header_units::inputs(&dir, imports, format).map_err(refused);
        let beside = ps.abs_source.parent().into_iter();
        let include_dirs = template.arguments.include_dirs.iter();
        let plain_dirs: Vec<_> = beside.chain(include_dirs.map(|dir| &**dir)).collect();
        // The file of a header, or the name of a system one that the
        // compiler finds. MSVC does not report the file it found.
        // Verus has no model of the file system. The plan relies on `dirs`
        // being the directories the compiler searches, in order, as
        // `system_header_search_uses_the_compiler_and_tracks_its_result`
        // tests. MSVC refuses an import that it finds elsewhere.
        let locate =
            |header: &str| match header_units::source(self.manifest_dir, self.out_dir, header) {
                (Some(root), path) => Ok(root.join(path)),
                (None, name) if format == ModuleFormat::Msvc => dirs
                    .iter()
                    .map(|dir| dir.join(name))
                    .find(|file| file.is_file())
                    .ok_or_else(|| BuildError::HeaderUnitMissing {
                        header: name.to_owned(),
                        target: self.name(),
                    }),
                (None, name) => Ok(name.into()),
            };
        // The rows pair the paths of each of `headers` with its unit.
        // Verus has no model of the files those paths come from, nor
        // checks this planner function. It assumes that the callers
        // pass every header the compile can import, as
        // `maps_give_a_unit_its_own_imports_and_a_source_all_it_reaches`
        // tests. GCC and MSVC refuse a header without a row.
        let map = |output: &Utf8PathBuf, headers: &[&str]| {
            let mut rows = Vec::new();
            for header in headers {
                let unit = header_units::artifact(&dir, header, format);
                let names = match format {
                    ModuleFormat::Gcc => {
                        let (root, name) =
                            header_units::source(self.manifest_dir, self.out_dir, header);
                        header_units::gcc_names(root, name, &plain_dirs, dirs)
                    }
                    ModuleFormat::Msvc => vec![locate(header)?],
                    _ => return Ok(None),
                };
                rows.extend(names.into_iter().map(|name| (name, unit.clone())));
            }
            if headers.is_empty() {
                return Ok(None);
            }
            // A plan before a build script ran can have other rows.
            // In one file, each plan would replace those of the other,
            // and Ninja would repeat the compile.  Equal digests do
            // no more than that.  That the digest is that of the rows
            // is not proven: `of_bytes` and `Debug` have no
            // specification.
            let digest = cabin_core::Checksum::of_bytes(format!("{rows:?}").as_bytes());
            header_units::header_map(output, &digest, rows, format)
                .map(|map| Some(Box::new(map)))
                .map_err(refused)
        };
        let reach =
            |imports| header_units::reachable(&ps.abs_source, imports, &self.target.header_units);
        let headers = reach(&ps.header_units)?;
        let all = map(&ps.object, &headers)?;
        plan.import_units(inputs(&ps.header_units)?, all, &template);
        for header in headers {
            let nested = self
                .target
                .header_units
                .get(header)
                .map_or(&[][..], Vec::as_slice);
            let system = header_units::source(self.manifest_dir, self.out_dir, header)
                .0
                .is_none();
            let object = header_units::artifact(&dir, header, format);
            let mut template = template.clone();
            // GCC turns an include of a header in the map into an
            // import, so a unit's map has only what it declares, and
            // for GCC the unit itself.
            let mut own = reach(nested)?;
            if format == ModuleFormat::Gcc {
                own.push(header);
            }
            template.header_map = map(&object, &own)?;
            let linked = header_units::linked(&object, format, objects);
            plan.header_unit(
                template,
                locate(header)?,
                object,
                system,
                linked,
                inputs(nested)?,
            )
            .map_err(|path| BuildError::HeaderUnitConflict { path })?;
        }
        Ok(())
    }
}

/// The compile, with `flags`, that precompiles `header` into `dir`.
/// [`Plan::precompile`] sets its mode.
fn precompile(
    flags: &CompileAction,
    format: PchFormat,
    header: Utf8PathBuf,
    dir: &camino::Utf8Path,
    req: &PlanRequest<'_>,
) -> (CompileAction, Box<PrecompiledHeader>) {
    let language = flags.standard.language();
    let (source, object, artifact, stub) = match format {
        // GCC reads `pch.h.gch` in place of `pch.h`.
        PchFormat::Gcc => {
            let artifact = dir.join("pch.h.gch");
            (
                dir.join("pch-source.h"),
                artifact.clone(),
                artifact,
                Some(dir.join("pch.h")),
            )
        }
        PchFormat::Clang => {
            let artifact = dir.join("pch.pch");
            (header.clone(), artifact.clone(), artifact, None)
        }
        PchFormat::Msvc => {
            let stub = dir.join(match language {
                SourceLanguage::C => "pch.c",
                SourceLanguage::Cxx => "pch.cpp",
            });
            (
                stub.clone(),
                dir.join("pch.obj"),
                dir.join("pch.pch"),
                Some(stub),
            )
        }
    };
    let pch = Box::new(PrecompiledHeader {
        format,
        header,
        artifact: artifact.clone(),
        stub,
    });
    let action = CompileAction {
        source,
        depfile: Some(depfile_path(&object)),
        object,
        clang_depfile: req.clang_cl.contains(&language) && req.compiler_wrapper.is_none(),
        description: format!("PCH {artifact}"),
        ..flags.clone()
    };
    (action, pch)
}
