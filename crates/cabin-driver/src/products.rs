//! The files each [`BuildAction`] writes, and [those it
//! reads](BuildAction::reads).
//!
//! The `spec` functions here are the one table of who writes what.
//! Verus proves the code that depends on it against it:
//! [`BuildAction::products`] lists the table's files and
//! [`BuildAction::products_for`] accounts for dependency tracking.
//! [`crate::lower()`] puts on a Ninja edge only files
//! the table gives its action, and [`crate::output_conflict`] finds
//! every two entries of the table that cannot both exist.

use camino::Utf8PathBuf;
use vstd::prelude::*;

use crate::Dialect;
#[cfg(verus_only)]
use crate::action::HeaderMap;
use crate::action::{BuildAction, CompileMode, LinkOutput, PchUse, SharedLibraryFormat};
#[cfg(verus_only)]
use crate::action::{CollateUnit, PchFormat};
#[cfg(verus_only)]
use crate::lower::{edge_implicit_inputs, edge_inputs, unit_scans};
#[cfg(verus_only)]
use crate::trusted::same_path;

verus! {

/// The paths `files` borrows.
pub open spec fn paths(files: Seq<&Utf8PathBuf>) -> Seq<Utf8PathBuf> {
    files.map_values(|file: &Utf8PathBuf| *file)
}

broadcast proof fn paths_push(files: Seq<&Utf8PathBuf>, file: &Utf8PathBuf)
    ensures
        #[trigger] paths(files.push(file)) == paths(files).push(*file),
{
    assert(paths(files.push(file)) =~= paths(files).push(*file));
}

/// `path`, if there is one.
pub open spec fn optional(path: Option<Utf8PathBuf>) -> Seq<Utf8PathBuf> {
    match path {
        Some(path) => seq![path],
        None => seq![],
    }
}

/// The module map a collation writes for each of `units`.
pub open spec fn unit_maps(units: Seq<CollateUnit>) -> Seq<Utf8PathBuf> {
    units.map_values(|unit: CollateUnit| unit.map)
}

/// The outputs of `action`'s Ninja edge, in the edge's order.
pub open spec fn edge_outputs(action: BuildAction) -> Seq<Utf8PathBuf> {
    match action {
        BuildAction::Compile(compile) => match compile.mode {
            CompileMode::Object => seq![compile.object],
            CompileMode::HeaderUnit { linked, .. } => seq![compile.object] + optional(linked),
            // MSVC writes the precompiled header beside the object.
            CompileMode::Precompile(pch) => if same_path(pch.artifact, compile.object) {
                seq![compile.object]
            } else {
                seq![compile.object, pch.artifact]
            },
            CompileMode::SyntaxOnly { stamp } => seq![stamp],
            CompileMode::Scan { report, .. } => seq![report],
        },
        BuildAction::Assemble(assemble) => seq![assemble.object],
        BuildAction::Archive(archive) => seq![archive.output],
        BuildAction::Link(link) => match link.produces {
            LinkOutput::SharedLibrary(SharedLibraryFormat::Coff { import_library }) => seq![
                link.output,
                import_library,
            ],
            _ => seq![link.output],
        },
        BuildAction::Collate(collate) => seq![collate.dyndep, collate.table] + unit_maps(
            collate.units@,
        ),
    }
}

/// The depfile `action`'s command writes when its dialect writes one.
pub open spec fn depfile(action: BuildAction) -> Option<Utf8PathBuf> {
    match action {
        BuildAction::Compile(compile) => compile.depfile,
        BuildAction::Assemble(assemble) => assemble.depfile,
        _ => None,
    }
}

/// The file of `map`, if there is one.
pub open spec fn map_file(map: Option<Box<HeaderMap>>) -> Seq<Utf8PathBuf> {
    match map {
        Some(map) => seq![map.file],
        None => seq![],
    }
}

/// What is written for `action` that its Ninja edge does not name: the
/// stub and GCC's source of a precompile and the header map, which the
/// Ninja writer writes, and the compiled module interface, which the
/// dyndep file gives the edge. A scan reads its compile's header map.
pub open spec fn written_beside(action: BuildAction) -> Seq<Utf8PathBuf> {
    match action {
        BuildAction::Compile(compile) => (if compile.mode is Scan {
            seq![]
        } else {
            map_file(compile.header_map)
        }) + match compile.mode {
            CompileMode::Precompile(pch) => optional(pch.stub) + if pch.format == PchFormat::Gcc {
                seq![compile.source]
            } else {
                seq![]
            },
            CompileMode::Object => match compile.modules {
                Some(modules) => optional(modules.interface),
                None => seq![],
            },
            _ => seq![],
        },
        _ => seq![],
    }
}

/// Planned paths, including a reserved depfile or response file.
pub open spec fn products(action: BuildAction) -> Seq<Utf8PathBuf> {
    edge_outputs(action) + optional(depfile(action)) + written_beside(action) + match action {
        BuildAction::Compile(c) => optional(c.module_response),
        _ => seq![],
    }
}

impl BuildAction {
    /// What the action reads: the `inputs` and then the `implicit_inputs`
    /// of its [`LoweredAction`](crate::LoweredAction), in their order.
    #[must_use]
    pub fn reads(&self) -> (files: Vec<&Utf8PathBuf>)
        ensures
            paths(files@) == edge_inputs(*self) + edge_implicit_inputs(*self),
    {
        broadcast use paths_push;

        let mut files = Vec::new();
        match self {
            BuildAction::Compile(compile) => {
                if !matches!(compile.mode, CompileMode::HeaderUnit { system: true, .. }) {
                    files.push(&compile.source);
                }
                if let (false, Some(modules)) =
                    (matches!(compile.mode, CompileMode::Scan { .. }), &compile.modules) {
                    files.push(&modules.map);
                }
                if let Some(PchUse::Binary(pch)) = &compile.pch {
                    files.push(&pch.artifact);
                }
                push_each(&mut files, &compile.flag_files);
                if let Some(map) = &compile.header_map {
                    files.push(&map.file);
                }
                push_each(&mut files, &compile.header_units);
            },
            BuildAction::Assemble(assemble) => files.push(&assemble.source),
            BuildAction::Archive(archive) => push_each(&mut files, &archive.inputs),
            BuildAction::Link(link) => {
                push_each(&mut files, &link.inputs);
                if let Some(stamp) = &link.rerun_stamp {
                    files.push(stamp);
                }
                push_each(&mut files, &link.flag_files);
            },
            BuildAction::Collate(collate) => {
                for unit in seen: &collate.units
                    invariant
                        files@.len() == seen.index(),
                        forall|i: int| 0 <= i < seen.index() ==> *#[trigger] files@[i] == collate.units@[i].scan,
                {
                    files.push(&unit.scan);
                }
                let ghost scans = files@;
                assert(paths(scans) =~= unit_scans(collate.units@));
                for dependency in seen: &collate.dependencies
                    invariant
                        files@.len() == scans.len() + seen.index(),
                        scans.is_prefix_of(files@),
                        forall|i: int| scans.len() <= i < files@.len()
                            ==> *#[trigger] files@[i] == collate.dependencies@[i - scans.len()].0,
                {
                    files.push(&dependency.0);
                }
            },
        }
        assert(paths(files@) =~= edge_inputs(*self) + edge_implicit_inputs(*self));
        files
    }

    /// The outputs of the action's Ninja edge, in the edge's order.
    #[must_use]
    pub fn outputs(&self) -> (files: Vec<&Utf8PathBuf>)
        ensures
            paths(files@) == edge_outputs(*self),
    {
        let mut files = Vec::new();
        match self {
            BuildAction::Compile(compile) => match &compile.mode {
                CompileMode::Object => files.push(&compile.object),
                CompileMode::HeaderUnit { linked, .. } => {
                    files.push(&compile.object);
                    if let Some(linked) = linked {
                        files.push(linked);
                    }
                },
                CompileMode::Precompile(pch) => {
                    files.push(&compile.object);
                    // MSVC writes the precompiled header beside the object.
                    if pch.artifact != compile.object {
                        files.push(&pch.artifact);
                    }
                },
                CompileMode::SyntaxOnly { stamp } => files.push(stamp),
                CompileMode::Scan { report, .. } => files.push(report),
            },
            BuildAction::Assemble(assemble) => files.push(&assemble.object),
            BuildAction::Archive(archive) => files.push(&archive.output),
            BuildAction::Link(link) => {
                files.push(&link.output);
                if let LinkOutput::SharedLibrary(SharedLibraryFormat::Coff { import_library }) =
                    &link.produces {
                    files.push(import_library);
                }
            },
            BuildAction::Collate(collate) => {
                files.push(&collate.dyndep);
                files.push(&collate.table);
                let mut done = 0;
                while done < collate.units.len()
                    invariant
                        done <= collate.units.len(),
                        paths(files@) == seq![collate.dyndep, collate.table] + unit_maps(
                            collate.units@.take(done as int),
                        ),
                    decreases collate.units.len() - done,
                {
                    let ghost before = files@;
                    let ghost units = collate.units@;
                    files.push(&collate.units[done].map);
                    done += 1;
                    assert(units.take(done as int) =~= units.take(done - 1).push(units[done - 1]));
                    assert(unit_maps(units.take(done as int)) =~= unit_maps(
                        units.take(done - 1),
                    ).push(units[done - 1].map));
                    assert(paths(files@) =~= paths(before).push(units[done - 1].map));
                }
                assert(collate.units@.take(done as int) =~= collate.units@);
            },
        }
        files
    }

    /// Products reserved by the plan, including a requested depfile
    /// even where the driver reports dependencies another way.
    #[must_use]
    pub fn products(&self) -> (files: Vec<&Utf8PathBuf>)
        ensures
            paths(files@) == products(*self),
    {
        let mut files = self.products_for(Dialect::GnuLike, false);
        if let BuildAction::Compile(crate::CompileAction { module_response: Some(path), .. }) = self {
            files.push(path);
        }
        assert(paths(files@) =~= products(*self));
        files
    }

    /// Outputs, actual depfile and side writes with Cabin's own flags.
    /// For clang-cl, paths needing translation switch the command to
    /// `/showIncludes`. User flags can add files, such as `.pdb` and
    /// `.ilk` for `/DEBUG`. Ninja removes its own response files.
    // shortcut: the `.exp` file `link.exe` writes beside an import
    // library is not listed; list it once Cabin should collect it.
    #[must_use]
    pub fn products_for(&self, dialect: Dialect, translated: bool) -> (files: Vec<&Utf8PathBuf>)
        ensures
            paths(files@) == edge_outputs(*self) + optional(
                if dialect == Dialect::Msvc && translated {
                    None
                } else {
                    crate::lower::edge_depfile(dialect, *self)
                },
            ) + written_beside(*self),
    {
        let mut files = self.outputs();
        match self {
            BuildAction::Compile(compile) => {
                let writes_depfile = matches!(dialect, Dialect::GnuLike)
                    || (compile.clang_depfile && !translated);
                if let (true, Some(depfile)) = (writes_depfile, &compile.depfile) {
                    files.push(depfile);
                }
                if let (false, Some(map)) =
                    (matches!(compile.mode, CompileMode::Scan { .. }), &compile.header_map) {
                    files.push(&map.file);
                }
                match (&compile.mode, &compile.modules) {
                    // The Ninja writer writes the stub and GCC's source.
                    (CompileMode::Precompile(pch), _) => {
                        if let Some(stub) = &pch.stub {
                            files.push(stub);
                        }
                        if pch.format.source().is_some() {
                            files.push(&compile.source);
                        }
                    },
                    (CompileMode::Object, Some(modules)) => {
                        if let Some(interface) = &modules.interface {
                            files.push(interface);
                        }
                    },
                    (CompileMode::Object, None)
                    | (CompileMode::HeaderUnit { .. } | CompileMode::SyntaxOnly { .. } | CompileMode::Scan { .. }, _) => {},
                }
            },
            BuildAction::Assemble(assemble) => {
                if let (Dialect::GnuLike, Some(depfile)) = (dialect, &assemble.depfile) {
                    files.push(depfile);
                }
            },
            BuildAction::Archive(_) | BuildAction::Link(_) | BuildAction::Collate(_) => {},
        }
        files
    }
}

/// Put `more` at the end of `files`.
fn push_each<'a>(files: &mut Vec<&'a Utf8PathBuf>, more: &'a [Utf8PathBuf])
    ensures
        paths(final(files)@) == paths(old(files)@) + more@,
{
    let ghost before = files@;
    for file in seen: more
        invariant
            files@.len() == before.len() + seen.index(),
            before.is_prefix_of(files@),
            forall|i: int| before.len() <= i < files@.len()
                ==> *#[trigger] files@[i] == more@[i - before.len()],
    {
        files.push(file);
    }
    assert(paths(files@) =~= paths(before) + more@);
}

/// Copies of `files`.
pub(crate) fn owned(files: &[&Utf8PathBuf]) -> (copies: Vec<Utf8PathBuf>)
    ensures
        copies@ == paths(files@),
{
    let mut copies = Vec::new();
    let mut done = 0;
    while done < files.len()
        invariant
            done <= files.len(),
            copies@ == paths(files@.take(done as int)),
        decreases files.len() - done,
    {
        copies.push(files[done].clone());
        done += 1;
        assert(files@.take(done as int) =~= files@.take(done - 1).push(files@[done - 1]));
        assert(copies@ =~= paths(files@.take(done as int)));
    }
    assert(files@.take(done as int) =~= files@);
    copies
}

} // verus!
