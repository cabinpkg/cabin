use camino::Utf8PathBuf;
#[cfg(verus_only)]
use vstd::prelude::*;
use vstd::prelude::{verus, verus_verify};

#[cfg(verus_only)]
use cabin_driver::path_text;
use cabin_driver::{BuildAction, CompileAction, CompileMode, Dialect, path_str};

use crate::PlannedStandardError;
use crate::standard_compat::StandardCompatViolation;

/// Backend-independent description of everything that needs to happen to
/// realize a build.  A backend (currently `cabin-ninja`) walks this graph,
/// lowers each semantic [`BuildAction`] to a concrete command via
/// [`cabin_driver::lower()`] for the graph's [`Dialect`], and emits the
/// equivalent build-system-specific representation.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct BuildGraph {
    /// All actions to execute.  Their order says nothing about
    /// dependencies: an action may read a file a later one writes, as a
    /// module's compile reads the dyndep file of the collation after it,
    /// and Ninja schedules by those files.  These are *semantic*
    /// actions: compile / archive / link intent, not pre-lowered argv.
    pub actions: Vec<BuildAction>,
    /// Command-line dialect every action in this graph is lowered for.
    /// The backend reads it to pick compile/archive/link spellings and
    /// the matching Ninja dependency-tracking mode.
    pub dialect: Dialect,
    /// Output paths that should be marked as default targets.
    pub default_outputs: Vec<Utf8PathBuf>,
    /// The final output of every selected library, executable, test,
    /// and example target in this graph's own context - an archive or
    /// a linked binary - keyed by `(package name, target name)`.  A
    /// Windows shared library is here as its import library, the file
    /// a link takes.  A target built only because a selected one
    /// depends on it is absent, so `cabin test --test a` never runs a
    /// test `a` depends on.
    /// A build script's executable is here too, under
    /// [`crate::BuildScript::name`].
    pub target_outputs: std::collections::BTreeMap<(String, String), Utf8PathBuf>,
    /// For each selected target, keyed as [`Self::target_outputs`],
    /// the shared libraries of this build it loads when it runs, each
    /// in a directory of its own.  Windows has no run path, so whoever
    /// starts the program there puts those directories on `PATH`.
    pub shared_libraries: std::collections::BTreeMap<(String, String), Vec<Utf8PathBuf>>,
    /// With [`crate::PlanRequest::export`], for each selected `library`,
    /// `shared-library`, and `header-only` target, keyed as [`Self::target_outputs`],
    /// what a build outside this one needs to use it.
    pub exports: std::collections::BTreeMap<(String, String), LibraryExport>,
    /// For each selected target, keyed as [`Self::target_outputs`], the
    /// `plugin` targets its `deps` name: the target name and the file
    /// of each, in the order of `deps`.  They are built with the
    /// target, and whoever starts the program tells it where they are.
    pub plugins: std::collections::BTreeMap<(String, String), Vec<(String, Utf8PathBuf)>>,
    /// Full names of every package with at least one planned target
    /// in this graph's own context.  Consumers that map build paths
    /// back to packages (progress banners, link diagnostics) restrict
    /// their lookups to the planned sets, so an unplanned workspace
    /// member whose bare name equals a planned package's scope can
    /// never win the reverse parse.  Sorted for determinism.
    pub planned_packages: std::collections::BTreeSet<String>,
    /// The `planned_packages` of the build-context plan folded in by
    /// [`Self::append`].  Kept apart because each plan rejects only its
    /// own bare-name/scope collisions: one context's bare package may
    /// share its name with the other context's scope.
    pub build_context_packages: std::collections::BTreeSet<String>,
    /// One entry per C/C++ source compile, used to emit
    /// `compile_commands.json`.  Both languages contribute entries
    /// with their language-appropriate compiler driver and flags
    /// recorded in `arguments`.
    pub compile_commands: Vec<CompileCommand>,
    /// Standards problems recorded against *planned* compiles.  The
    /// planner records these instead of failing eagerly: the
    /// `cabin check` rewrite prunes dependency compiles after
    /// planning, and a violation that does not survive into the
    /// final graph must not gate the command.  The CLI surfaces
    /// survivors through [`crate::validate_planned_standards`]
    /// before anything is written.
    pub standard_violations: Vec<StandardViolation>,
    /// Violated dependency edges from the post-resolution
    /// standard-compatibility pass ([`crate::standard_compat`]).
    /// Always empty unless the pass ran
    /// ([`crate::PlanRequest::standard_compat`]).  The CLI renders
    /// non-ignored records as errors that fail the command and
    /// `ignored` records as unchecked-edge notes; the `cabin check`
    /// rewrite carries them through unchanged (they describe
    /// resolved edges, not planned compiles).
    pub standard_compat_violations: Vec<StandardCompatViolation>,
    /// Where a declared precompiled header goes unread.
    pub pch_notes: Vec<PchNote>,
    /// For each name that the flags of an action give, a file and the
    /// text to write there: what the planner found under the name.  A link
    /// has one more, for the files in the directories it searches.  It is
    /// an input of every action whose flags give the name.  Ninja compares
    /// modification times only, so it would miss that a name leads to
    /// another, older file now, or to none.  For each list of directories
    /// that a compile searches there is one too, which says what headers
    /// have a choice there.
    pub flag_stamps: std::collections::BTreeMap<Utf8PathBuf, String>,
}

/// A compile that does not read its target's precompiled header, or
/// (with no `source`) a precompiled header no compile reads.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(verus_only, verifier::allow(autoderive_clone_without_spec))]
#[verus_verify]
pub struct PchNote {
    pub target: String,
    pub language: cabin_core::SourceLanguage,
    /// The header, as the manifest declares it.
    pub header: Utf8PathBuf,
    pub source: Option<Utf8PathBuf>,
    pub reason: &'static str,
}

/// The collation for one visible provider and the two roots from
/// which its planned sources may come. Names are known only after a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct ModuleExport {
    pub target: String,
    pub table: Utf8PathBuf,
    pub dyndep: Utf8PathBuf,
    pub source_root: Utf8PathBuf,
    pub generated_root: Utf8PathBuf,
}

verus! {

impl ModuleExport {
    pub open spec fn provides(&self, c: CompileAction, interface: Seq<char>) -> bool {
        &&& c.mode is Scan
        &&& c.modules matches Some(m)
            && path_text(m.dyndep) == path_text(self.dyndep)
            && (m.interface matches Some(path) && path_text(path) == interface)
    }

    /// Recover a planned source from its compiled interface. A table
    /// names a BMI, never a path to install. The plan gives each
    /// provider its own dyndep file and each compile its own BMI.
    #[must_use]
    pub fn scan<'a>(&self, actions: &'a [BuildAction], interface: &str)
        -> (found: Option<(&'a CompileAction, &'a Utf8PathBuf)>)
        ensures match found {
            Some((c, path)) => actions@.contains(BuildAction::Compile(*c))
                && self.provides(*c, interface@)
                && (c.mode matches CompileMode::Scan { report, .. } && report == *path),
            None => forall|i: int| 0 <= i < actions.len() ==>
                !(#[trigger] actions@[i] matches BuildAction::Compile(c)
                    && self.provides(c, interface@)),
        },
    {
        for action in rows: actions
            invariant forall|i: int| 0 <= i < rows.index() ==>
                !(#[trigger] actions@[i] matches BuildAction::Compile(c)
                    && self.provides(c, interface@)),
        {
            let BuildAction::Compile(c) = action else { continue };
            let CompileMode::Scan { report: path, .. } = &c.mode else { continue };
            if matches!(&c.modules, Some(m) if path_str(&m.dyndep) == path_str(&self.dyndep)
                && matches!(&m.interface, Some(bmi) if path_str(bmi) == interface))
            {
                assert(actions@[rows.index() as int] == BuildAction::Compile(*c));
                return Some((c, path));
            }
        }
        None
    }
}

} // verus!

/// What a build outside this one needs to use a library target: what
/// a target with that one dependency compiles and links with.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct LibraryExport {
    /// The files a link names, in link order: the library's own (none
    /// for a `header-only` target), then those of every library it
    /// depends on.
    pub libraries: Vec<Utf8PathBuf>,
    /// The modules a dependent can import, excluding private link inputs.
    pub modules: Vec<ModuleExport>,
    /// The include directories its dependents compile with: its own
    /// and those its public dependencies pass on.
    pub include_dirs: Vec<Utf8PathBuf>,
    /// The `interface-defines` its dependents compile with.
    pub defines: Vec<String>,
    /// The system libraries a link names after [`Self::libraries`], by
    /// bare name.
    pub link_libs: Vec<String>,
    /// The Apple frameworks a link names, by bare name.
    pub frameworks: Vec<String>,
    /// Those a link names weakly.
    pub weak_frameworks: Vec<String>,
    /// The argument that has a link load its Objective-C classes and
    /// categories, if it takes in any.
    pub objective_c: Option<&'static str>,
    /// The oldest C standard its dependents may compile its headers
    /// with, when it declares one.
    pub c_standard: Option<cabin_core::CStandard>,
    /// The oldest C++ standard, likewise.
    pub cxx_standard: Option<cabin_core::CxxStandard>,
    /// A link with it takes C++ objects, and so the C++ runtime.
    pub links_cxx: bool,
    /// The first of [`Self::libraries`] is the library's own file,
    /// which a `header-only` target has none of.
    pub own_file: bool,
    /// The shared libraries of this build a program that links it
    /// loads when it runs, its own first when it is one.
    pub shared_libraries: Vec<Utf8PathBuf>,
    /// The library is a shared one.
    pub shared: bool,
}

impl BuildGraph {
    /// Fold the build context's plan into the target context's, so
    /// one Ninja file builds both.  The two plans' outputs live under
    /// different directories, so neither writes a file of the other's.
    /// `target_outputs` keeps the target context's only, so a lookup
    /// by name never answers with a build-machine artifact.
    pub fn append(&mut self, other: BuildGraph) {
        debug_assert_eq!(self.dialect, other.dialect);
        self.actions.extend(other.actions);
        self.default_outputs.extend(other.default_outputs);
        self.build_context_packages.extend(other.planned_packages);
        self.compile_commands.extend(other.compile_commands);
        self.standard_violations.extend(other.standard_violations);
        self.standard_compat_violations
            .extend(other.standard_compat_violations);
        self.pch_notes.extend(other.pch_notes);
        self.flag_stamps.extend(other.flag_stamps);
    }
}

/// One standards problem recorded against a planned action.  It
/// carries the offending action's output path so the `cabin check`
/// rewrite can prune violations with the same path filter as the
/// compiles they belong to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct StandardViolation {
    /// Object path of the offending compile (for an interface
    /// incompatibility or conflicting define, one of the target's
    /// compiles; for an assembly source, the object it would have
    /// produced; for a link, its output).
    pub object: Utf8PathBuf,
    pub error: PlannedStandardError,
}

/// Which side of an interface requirement a consuming compile
/// fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[verus_verify]
pub enum InterfaceViolationKind {
    /// The consumer's level is below the requirement's minimum.
    BelowMinimum { min: &'static str },
    /// The consumer's level is above the requirement's maximum.
    AboveMaximum { max: &'static str },
}

/// One entry of a Clang JSON Compilation Database.
///
/// `arguments` is kept as a list so each backend / consumer can render it
/// however the format requires (LLVM accepts both `command` and
/// `arguments` keys; `cabin-ninja` emits `arguments`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct CompileCommand {
    pub directory: Utf8PathBuf,
    pub file: Utf8PathBuf,
    pub arguments: Vec<String>,
    pub output: Utf8PathBuf,
}
