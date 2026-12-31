//! Validate that a detected toolchain can run the commands the
//! backend emits.
//!
//! The planner emits commands in one of two dialects - GCC/Clang-style
//! or MSVC-style - chosen by the lead compiler: the C++ compiler, or the
//! C compiler of a toolchain without one.  `cabin_driver`'s lowering
//! spells each action's argv.  Any compiler / archiver that
//! cannot run those shapes - or that lacks the flag for a *requested*
//! language standard - is rejected up front rather than left to fail
//! with a confusing Ninja error.

use std::collections::{BTreeSet, HashMap};
use std::hash::BuildHasher;

#[cfg(verus_only)]
use cabin_core::language_standard::{language_of, lemma_c_levels_are_a_chain};
use cabin_core::{
    ArchiverKind, CStandard, CompilerKind, CxxStandard, FpContract, LanguageStandard,
    ResolvedLanguageStandards, ResolvedToolchain, SourceLanguage, ToolKind,
    ToolchainDetectionReport, classify_source, effective_c, effective_cxx, validate_ar_for_backend,
    validate_c_standards, validate_cc_for_backend, validate_cxx_for_backend,
    validate_cxx_standards, validate_fp_contract_off,
};
use cabin_driver::BuildAction;
#[cfg(verus_only)]
use cabin_driver::{
    conflict::{all_products, conflict, key},
    lower::fp_contract_off,
};
use cabin_workspace::PackageGraph;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::{laws_cmp::obeys_cmp, std_specs::btree::btree_set_inv};

use crate::error::BuildError;

/// The set of language standards a build's compiles request, per
/// language.  A language's set is empty iff no compile of that
/// language exists, which is the signal the C-compiler checks key
/// on.
///
/// The authoritative form is [`requested_standards_of`], derived
/// from a planned [`crate::BuildGraph`] so it covers exactly the compiles
/// the build will run - no more (an unbuilt sibling target must not
/// gate validation) and no less. [`collect_requested_standards`]
/// is the pre-plan package-level approximation used only where a
/// value is needed *before* planning (the MSVC `/external:I`
/// fallback decision).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[verus_verify]
pub struct RequestedStandards {
    pub c: BTreeSet<CStandard>,
    pub cxx: BTreeSet<CxxStandard>,
    /// The languages with a compile whose target sets
    /// `fp-contract = "off"`.  Only [`requested_standards_of`] fills
    /// it.
    pub fp_contract_off: Vec<SourceLanguage>,
}

impl RequestedStandards {
    /// Whether any selected target compiles a `.c` source - the
    /// signal that scopes the C-compiler checks.
    #[must_use]
    pub fn has_c_sources(&self) -> bool {
        !self.c.is_empty()
    }
}

verus! {

/// Whether `action` is a compile of `language` whose target sets
/// `fp-contract = "off"`.
pub open spec fn compiles_fp_contract_off(action: BuildAction, language: SourceLanguage) -> bool {
    action matches BuildAction::Compile(compile) && fp_contract_off(compile.arguments)
        && language_of(compile.standard) == language
}

/// The exact standards a planned build requests: every compile
/// action in the graph contributes its typed standard.  This is the
/// set [`validate_toolchain_standards`] takes.
#[must_use]
pub fn requested_standards_of(graph: &crate::BuildGraph) -> (requested: RequestedStandards)
    ensures
        forall|language: SourceLanguage| #[trigger]
            requested.fp_contract_off@.contains(language) <==> exists|i: int|
                0 <= i < graph.actions@.len() && #[trigger] compiles_fp_contract_off(
                    graph.actions@[i],
                    language,
                ),
        // `validate_toolchain_standards` checks the C compiler only
        // when a C standard is requested.
        requested.fp_contract_off@.contains(SourceLanguage::C) ==> !requested.c@.is_empty(),
{
    let mut c = BTreeSet::new();
    let mut cxx = BTreeSet::new();
    let mut fp_contract_off = Vec::new();
    proof {
        lemma_c_levels_are_a_chain();
    }
    for action in iter: &graph.actions
        invariant
            iter.seq() == graph.actions@.as_ref(),
            obeys_cmp::<CStandard>(),
            btree_set_inv(&c),
            forall|language: SourceLanguage| #[trigger]
                fp_contract_off@.contains(language) <==> exists|i: int|
                    0 <= i < iter.index() && #[trigger] compiles_fp_contract_off(
                        graph.actions@[i],
                        language,
                    ),
            fp_contract_off@.contains(SourceLanguage::C) ==> !c@.is_empty(),
    {
        if let BuildAction::Compile(compile) = action {
            match compile.standard {
                LanguageStandard::C(standard) => {
                    c.insert(standard);
                },
                LanguageStandard::Cxx(standard) => {
                    cxx.insert(standard);
                },
            }
            let language = compile.standard.language();
            let ghost before = fp_contract_off@;
            if matches!(compile.arguments.fp_contract, Some(FpContract::Off))
                && !fp_contract_off.contains(&language) {
                fp_contract_off.push(language);
            }
            proof {
                let next = graph.actions@[iter.index() as int];
                assert forall|l: SourceLanguage| #[trigger]
                    fp_contract_off@.contains(l) == (before.contains(l)
                        || compiles_fp_contract_off(next, l)) by {
                    vstd::seq_lib::lemma_seq_contains_after_push(before, language, l);
                }
            };
        }
    }
    RequestedStandards { c, cxx, fp_contract_off }
}

} // verus!

/// Pre-plan approximation of [`requested_standards_of`]: walk every
/// selected package's targets and classify each declared source.
/// Over-approximates per target (it cannot know which targets the
/// plan will reach), so it must not gate validation - use it only
/// for decisions needed before planning, like the MSVC
/// `/external:I` fallback.  Dev-only targets (`test` / `example`)
/// contribute only for packages in `dev_for`, mirroring
/// dev-dependency activation.
#[must_use]
pub fn collect_requested_standards<S: BuildHasher>(
    graph: &PackageGraph,
    selected: &BTreeSet<usize>,
    standards: &HashMap<usize, ResolvedLanguageStandards, S>,
    dev_for: &BTreeSet<String>,
) -> RequestedStandards {
    let mut out = RequestedStandards::default();
    for &idx in selected {
        let Some(pkg) = graph.packages.get(idx) else {
            continue;
        };
        let resolved = standards.get(&idx).copied().unwrap_or_default();
        let include_dev = dev_for.contains(pkg.package.name.as_str());
        for target in &pkg.package.targets {
            if target.kind.is_dev_only() && !include_dev {
                continue;
            }
            // A missing effective standard is a manifest-load error;
            // this over-approximation simply skips such sources.
            for source in target.declared_sources() {
                match classify_source(source) {
                    Some(SourceLanguage::C) => {
                        if let Some(resolved) = effective_c(&resolved, target) {
                            out.c.insert(resolved.standard);
                        }
                    }
                    Some(SourceLanguage::Cxx) => {
                        if let Some(resolved) = effective_cxx(&resolved, target) {
                            out.cxx.insert(resolved.standard);
                        }
                    }
                    None => {}
                }
            }
        }
    }
    out
}

/// Validate that the lead compiler and archiver in `report` can
/// execute the command shapes emitted by the current backend.
/// Returns the first problem encountered so users see one
/// actionable error, not a wall of unrelated failures.
///
/// Each tool is held to its dialect's contract.  The MSVC dialect
/// drives `cl.exe` / `lib.exe`; the GCC/Clang dialect drives a
/// GCC-style compiler (GCC-style flags plus depfile) and an
/// `ar`-compatible archiver.  The optional C compiler and every
/// language-standard check are validated separately by
/// [`validate_toolchain_standards`], post-plan, gated on the
/// compiles the plan emits - a `cc` slot (or a sibling
/// target's C source) that no planned compile uses must not gate
/// the build.
///
/// Beyond the per-tool checks, the lead compiler and the archiver must
/// belong to the *same* dialect: Cabin emits one command-line
/// dialect per build, so an MSVC compiler paired with a GNU `ar`
/// (or the reverse) is rejected rather than left to fail
/// mid-build.
///
/// `toolchain` is the matching [`ResolvedToolchain`] - we use it
/// to recover the user-visible spec strings (`clang++`,
/// `/opt/llvm/bin/clang++`) for the error messages.
///
/// # Errors
/// Returns [`BuildError::UnsupportedToolchain`] (wrapping the
/// [`cabin_core::ToolDetectionError`] from the first failing
/// `validate_*_for_backend` check) when a tool cannot run its
/// dialect's command shapes, and [`BuildError::MixedToolchainDialects`]
/// when the resolved tools span both dialects.
pub fn validate_toolchain_for_backend(
    toolchain: &ResolvedToolchain,
    report: &ToolchainDetectionReport,
) -> Result<(), BuildError> {
    let lead = toolchain.lead();
    let lead_spec = lead.spec.display();
    let lead_kind = report.lead().identity.kind;
    if lead.kind == ToolKind::CCompiler {
        validate_cc_for_backend(&lead_spec, lead_kind)?;
    } else {
        validate_cxx_for_backend(&lead_spec, lead_kind)?;
    }
    let ar_spec = toolchain.ar.spec.display();
    validate_ar_for_backend(&ar_spec, report.ar.identity.kind)?;

    // Both tools individually run; now require them to share a
    // dialect.  The lead compiler picks it (MSVC `cl` vs GCC/Clang)
    // and the archiver must match.
    let lead_is_msvc = lead_kind.speaks_msvc_dialect();
    let ar_is_msvc = report.ar.identity.kind == ArchiverKind::Lib;
    if lead_is_msvc != ar_is_msvc {
        return Err(BuildError::MixedToolchainDialects {
            detail: format!(
                "{} `{lead_spec}` is {}, but archiver `{ar_spec}` is {}",
                lead.kind.human_label(),
                dialect_label(lead_is_msvc),
                dialect_label(ar_is_msvc),
            ),
        });
    }
    Ok(())
}

/// Validate the plan-dependent half of the toolchain contract:
/// every language standard in `requested`, plus - when the plan
/// compiles C - the C compiler's backend shape and
/// dialect coherence. `requested` is derived from the *final*
/// planned graph via [`requested_standards_of`] (after the
/// `cabin check` rewrite when applicable), so only compiles the
/// command will run participate: an unbuilt sibling target, an
/// unrelated C executable in a dependency package, or a dependency
/// compile that `cabin check` drops can never gate the build.
/// Runs after `plan()` and before any Ninja file is written; the
/// plan-independent compiler and archiver shape checks in
/// [`validate_toolchain_for_backend`] stay pre-plan so a broken
/// toolchain still fails fast.
///
/// # Errors
/// Returns [`BuildError::UnsupportedToolchain`] wrapping the first
/// failing check ([`cabin_core::ToolDetectionError::CxxLacksStandard`],
/// [`cabin_core::ToolDetectionError::CLacksStandard`],
/// [`cabin_core::ToolDetectionError::LacksFpContractOff`], or a C
/// backend-shape error) and [`BuildError::MixedToolchainDialects`]
/// when a C compile exists but the C compiler's dialect differs
/// from the C++ compiler's.
pub fn validate_toolchain_standards(
    toolchain: &ResolvedToolchain,
    report: &ToolchainDetectionReport,
    requested: &RequestedStandards,
) -> Result<(), BuildError> {
    // `fp-contract` first: its floor is above every `/std:` one.
    if let (Some(cxx_tool), Some(cxx)) = (toolchain.cxx.as_ref(), report.cxx.as_ref()) {
        let cxx_spec = cxx_tool.spec.display();
        let off = &requested.fp_contract_off;
        validate_fp_contract_off(&cxx_spec, &cxx.identity, SourceLanguage::Cxx, off)?;
        validate_cxx_standards(&cxx_spec, &cxx.identity, &requested.cxx)?;
    }
    // The C compiler is only validated when a C compile was
    // planned.  The resolver fills the optional `cc` slot from the
    // host default fallback (`cl` on Windows) even for a C++-only
    // build, so checking it unconditionally would reject e.g.
    // `CXX=clang++` against a never-used default `cc=cl`.
    if requested.has_c_sources()
        && let (Some(cc_tool), Some(cc_detection)) = (toolchain.cc.as_ref(), report.cc.as_ref())
    {
        let cc_spec = cc_tool.spec.display();
        validate_cc_for_backend(&cc_spec, cc_detection.identity.kind)?;
        // Without a C++ compiler the C compiler is the lead, so this
        // only compares the two when both exist.
        let lead = toolchain.lead();
        let lead_is_msvc = report.lead().identity.kind.speaks_msvc_dialect();
        let cc_is_msvc = cc_detection.identity.kind.speaks_msvc_dialect();
        if cc_is_msvc != lead_is_msvc {
            return Err(BuildError::MixedToolchainDialects {
                detail: format!(
                    "{} `{}` is {}, but C compiler `{cc_spec}` is {}",
                    lead.kind.human_label(),
                    lead.spec.display(),
                    dialect_label(lead_is_msvc),
                    dialect_label(cc_is_msvc),
                ),
            });
        }
        let off = &requested.fp_contract_off;
        validate_fp_contract_off(&cc_spec, &cc_detection.identity, SourceLanguage::C, off)?;
        validate_c_standards(&cc_spec, &cc_detection.identity, &requested.c)?;
    }
    Ok(())
}

/// Surface the first [`crate::StandardViolation`] the planner recorded
/// that survived into the final graph (after the `cabin check`
/// rewrite, when applicable).  Must run before anything is
/// written. For a compile database alone, use [`validate_compile_standards`].
///
/// # Errors
/// Returns [`BuildError::PlannedStandard`] for the first surviving
/// violation.
#[verus_spec(result =>
    ensures
        match result {
            Ok(()) => graph.standard_violations@.len() == 0,
            Err(error) => graph.standard_violations@.len() > 0
                && error == BuildError::PlannedStandard(graph.standard_violations@[0].error),
        },
)]
pub fn validate_planned_standards(graph: &crate::BuildGraph) -> Result<(), BuildError> {
    match graph.standard_violations.first() {
        Some(violation) => Err(BuildError::PlannedStandard(violation.error.clone())),
        None => Ok(()),
    }
}

verus! {

/// A compile database must surface every omitted compile, even when tool
/// detection is fail-soft. It never consumes the planned link commands.
///
/// # Errors
/// Returns [`BuildError::PlannedStandard`] for the first non-link violation.
pub fn validate_compile_standards(graph: &crate::BuildGraph) -> (result: Result<(), BuildError>)
    ensures ({
        let v = graph.standard_violations@;
        match result {
            Ok(()) => forall|i: int| 0 <= i < v.len() ==> v[i].error is StdModuleLink,
            Err(e) => exists|i: int| 0 <= i < v.len() && !(v[i].error is StdModuleLink)
                && e == BuildError::PlannedStandard(v[i].error)
                && forall|j: int| 0 <= j < i ==> v[j].error is StdModuleLink,
        }
    }),
{
    for violation in iter: &graph.standard_violations
        invariant forall|j: int| 0 <= j < iter.index() ==>
            (#[trigger] graph.standard_violations@[j]).error is StdModuleLink,
    {
        if !matches!(violation.error, crate::PlannedStandardError::StdModuleLink { .. }) {
            return Err(BuildError::PlannedStandard(violation.error.clone()));
        }
    }
    Ok(())
}

} // verus!

/// Refuse `graph` when two of its actions would write one path, or one
/// would write a file where another's output needs a directory, as the
/// filesystem holding `profile_dir`, where the outputs go, compares
/// paths: a target named `libfoo.a` beside a library `foo`, an
/// executable named `obj`, or one source listed twice.  Sharing an
/// input is fine; every output has exactly one writer.  Runs on the
/// final graph before any output or Ninja file is written, so a
/// collision fails the command instead of letting one output overwrite
/// another.  Nor may Clang keep the text of two module interfaces under
/// one name, by which their importers tell them apart.
///
/// # Errors
/// [`BuildError::OutputPathConflict`] naming the first such pair, or
/// [`BuildError::SharedInterfaceTemps`] for two kept texts.
pub fn validate_output_paths(
    graph: &crate::BuildGraph,
    profile_dir: &std::path::Path,
) -> Result<(), BuildError> {
    let ignores_case = cabin_fs::ignores_case(profile_dir);
    validate_output_paths_folding(graph, ignores_case)?;
    crate::saved_temps::validate_kept_interfaces(graph, ignores_case.unwrap_or(true))
}

verus! {

pub(crate) open spec fn output_validation(
    graph: &crate::BuildGraph,
    fold: bool,
    result: Result<(), BuildError>,
) -> bool {
    let files = all_products(graph.actions@);
    match result {
        Ok(()) => forall|i: int, j: int| !#[trigger] conflict(files, fold, i, j),
        Err(BuildError::OutputPathConflict { first, second, reason }) =>
            exists|i: int, j: int|
                conflict(files, fold, i, j)
                && first == #[trigger] files[i] && second == #[trigger] files[j]
                && reason@ == if key(first, fold) != key(second, fold) {
                    "the second needs a directory where the first is a file"@
                } else if cabin_driver::same_path(first, second) {
                    "they are the same file"@
                } else {
                    "they differ only in letter case, which this filesystem ignores"@
                },
        _ => false,
    }
}

} // verus!

/// The whole output tree is taken to share the profile directory's
/// setting. If the probe is inconclusive, compare ignoring case.
#[verus_spec(result =>
    ensures
        output_validation(graph, ignores_case != Some(false), result),
)]
pub(crate) fn validate_output_paths_folding(
    graph: &crate::BuildGraph,
    ignores_case: Option<bool>,
) -> Result<(), BuildError> {
    let fold_case = ignores_case.unwrap_or(true);
    let Some(conflict) = cabin_driver::output_conflict(&graph.actions, fold_case) else {
        return Ok(());
    };
    let reason = if conflict.nested {
        "the second needs a directory where the first is a file"
    } else if *conflict.first == *conflict.second {
        "they are the same file"
    } else {
        "they differ only in letter case, which this filesystem ignores"
    };
    Err(BuildError::OutputPathConflict {
        first: conflict.first.clone(),
        second: conflict.second.clone(),
        reason,
    })
}

/// Human-readable dialect name for the mixed-toolchain diagnostic.
fn dialect_label(is_msvc: bool) -> &'static str {
    if is_msvc { "MSVC" } else { "GCC/Clang-style" }
}

/// Whether every compiler that will run a compile in this build
/// accepts the MSVC-dialect distinct system-include spelling
/// (`/external:W0` + `/external:I <dir>`).  Mirrors
/// [`validate_toolchain_standards`]'s contract for the optional
/// `cc` slot: the C compiler only weighs in when a C source exists,
/// because the planner never invokes it otherwise.
///
/// The planner consults the answer through
/// [`crate::PlanRequest::msvc_external_includes`].
#[must_use]
pub fn msvc_external_includes_supported(
    report: &ToolchainDetectionReport,
    has_c_sources: bool,
) -> bool {
    let cxx_ok = report
        .cxx
        .as_ref()
        .is_none_or(|cxx| cxx.capabilities.external_include_dirs.supported);
    let cc_ok = !has_c_sources
        || report
            .cc
            .as_ref()
            .is_none_or(|cc| cc.capabilities.external_include_dirs.supported);
    cxx_ok && cc_ok
}

verus! {

/// Whether the detected compiler of `language` is a `kind`.
pub open spec fn compiled_by(
    report: ToolchainDetectionReport,
    language: SourceLanguage,
    kind: CompilerKind,
) -> bool {
    match language {
        SourceLanguage::C => report.cc matches Some(cc) && cc.identity.kind == kind,
        SourceLanguage::Cxx => report.cxx matches Some(cxx) && cxx.identity.kind == kind,
    }
}

/// The languages whose detected compiler is `clang-cl`, for
/// [`crate::PlanRequest::clang_cl`].
#[must_use]
pub fn clang_cl_languages(report: &ToolchainDetectionReport) -> (languages: Vec<SourceLanguage>)
    ensures
        forall|language: SourceLanguage| #[trigger]
            languages@.contains(language) == compiled_by(*report, language, CompilerKind::ClangCl),
{
    languages_compiled_by(report, CompilerKind::ClangCl)
}

/// The languages whose detected compiler is GCC, for
/// [`crate::PlanRequest::gcc`].
#[must_use]
pub fn gcc_languages(report: &ToolchainDetectionReport) -> (languages: Vec<SourceLanguage>)
    ensures
        forall|language: SourceLanguage| #[trigger]
            languages@.contains(language) == compiled_by(*report, language, CompilerKind::Gcc),
{
    languages_compiled_by(report, CompilerKind::Gcc)
}

fn languages_compiled_by(
    report: &ToolchainDetectionReport,
    kind: CompilerKind,
) -> (languages: Vec<SourceLanguage>)
    ensures
        forall|language: SourceLanguage| #[trigger]
            languages@.contains(language) == compiled_by(*report, language, kind),
{
    broadcast use vstd::seq_lib::lemma_seq_contains_after_push;

    let mut languages = Vec::new();
    if matches!(&report.cc, Some(cc) if cc.identity.kind == kind) {
        languages.push(SourceLanguage::C);
    }
    if matches!(&report.cxx, Some(cxx) if cxx.identity.kind == kind) {
        languages.push(SourceLanguage::Cxx);
    }
    languages
}

} // verus!

/// How each language's detected compiler precompiles a header, for
/// [`crate::PlanRequest::pch`]; a compiler Cabin does not know has
/// no entry.
#[must_use]
pub fn pch_formats(
    report: &ToolchainDetectionReport,
) -> Vec<(SourceLanguage, cabin_driver::PchFormat)> {
    use cabin_core::CompilerKind;
    use cabin_driver::PchFormat;
    [
        (SourceLanguage::C, report.cc.as_ref()),
        (SourceLanguage::Cxx, report.cxx.as_ref()),
    ]
    .into_iter()
    .filter_map(|(language, compiler)| {
        let format = match compiler?.identity.kind {
            CompilerKind::Gcc => PchFormat::Gcc,
            CompilerKind::Clang | CompilerKind::AppleClang => PchFormat::Clang,
            CompilerKind::Msvc | CompilerKind::ClangCl => PchFormat::Msvc,
            CompilerKind::Unknown => return None,
        };
        Some((language, format))
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cabin_core::{
        ArchiverIdentity, ArchiverKind, CompilerIdentity, CompilerKind, CompilerVersion,
        ResolvedTool, ResolvedToolchain, StandardDeclaration, ToolDetection, ToolKind, ToolSource,
        ToolSpec, derive_ar_capabilities, derive_cxx_capabilities,
    };
    use camino::Utf8PathBuf;
    use std::assert_matches;

    fn requested(c: &[CStandard], cxx: &[CxxStandard]) -> RequestedStandards {
        RequestedStandards {
            c: c.iter().copied().collect(),
            cxx: cxx.iter().copied().collect(),
            fp_contract_off: Vec::new(),
        }
    }

    /// A C++17 build, optionally with C11.
    fn requested_defaults(with_c: bool) -> RequestedStandards {
        if with_c {
            requested(&[CStandard::C11], &[CxxStandard::Cxx17])
        } else {
            requested(&[], &[CxxStandard::Cxx17])
        }
    }

    fn make_toolchain(cxx_spec: &str, ar_spec: &str) -> ResolvedToolchain {
        ResolvedToolchain {
            cxx: Some(ResolvedTool {
                kind: ToolKind::CxxCompiler,
                path: Utf8PathBuf::from("/bin").join(cxx_spec),
                spec: ToolSpec::Name(cxx_spec.into()),
                source: ToolSource::Default,
            }),
            ar: ResolvedTool {
                kind: ToolKind::Archiver,
                path: Utf8PathBuf::from("/bin").join(ar_spec),
                spec: ToolSpec::Name(ar_spec.into()),
                source: ToolSource::Default,
            },
            cc: None,
        }
    }

    fn report_for(cxx: CompilerIdentity, ar: ArchiverIdentity) -> ToolchainDetectionReport {
        let cxx_caps = derive_cxx_capabilities(&cxx);
        let ar_caps = derive_ar_capabilities(&ar);
        ToolchainDetectionReport {
            cxx: Some(ToolDetection {
                path: Utf8PathBuf::from("/bin/cxx"),
                identity: cxx,
                capabilities: cxx_caps,
            }),
            cc: None,
            ar: ToolDetection {
                path: Utf8PathBuf::from("/bin/ar"),
                identity: ar,
                capabilities: ar_caps,
            },
        }
    }

    #[test]
    fn accepts_clang_with_gnu_ar() {
        let toolchain = make_toolchain("clang++", "ar");
        let report = report_for(
            CompilerIdentity {
                kind: CompilerKind::Clang,
                version: CompilerVersion::parse("17.0.6"),
                target: None,
                raw_version_line: "clang version 17.0.6".into(),
            },
            ArchiverIdentity {
                kind: ArchiverKind::Ar,
                version: CompilerVersion::parse("2.40"),
                raw_version_line: "GNU ar".into(),
            },
        );
        validate_toolchain_for_backend(&toolchain, &report).unwrap();
    }

    #[test]
    fn accepts_full_msvc_toolchain() {
        let toolchain = make_toolchain("cl.exe", "lib.exe");
        let report = report_for(
            CompilerIdentity {
                kind: CompilerKind::Msvc,
                version: None,
                target: None,
                raw_version_line: "Microsoft Optimizing Compiler".into(),
            },
            ArchiverIdentity {
                kind: ArchiverKind::Lib,
                version: None,
                raw_version_line: "Microsoft Library Manager".into(),
            },
        );
        validate_toolchain_for_backend(&toolchain, &report).unwrap();
    }

    #[test]
    fn msvc_external_includes_follow_the_cl_version() {
        let lib = || ArchiverIdentity {
            kind: ArchiverKind::Lib,
            version: None,
            raw_version_line: "Microsoft Library Manager".into(),
        };
        let cl = |version: &str| CompilerIdentity {
            kind: CompilerKind::Msvc,
            version: CompilerVersion::parse(version),
            target: None,
            raw_version_line: format!("Microsoft Optimizing Compiler {version}"),
        };
        let modern = report_for(cl("19.29.30133"), lib());
        assert!(msvc_external_includes_supported(&modern, false));
        let old = report_for(cl("19.20.27508"), lib());
        assert!(!msvc_external_includes_supported(&old, false));
    }

    #[test]
    fn msvc_external_includes_consider_cc_only_with_c_sources() {
        // A modern C++ `cl` paired with an old C `cl`: the C compiler
        // only matters when a C source will be compiled.
        let lib = ArchiverIdentity {
            kind: ArchiverKind::Lib,
            version: None,
            raw_version_line: "Microsoft Library Manager".into(),
        };
        let modern_cl = CompilerIdentity {
            kind: CompilerKind::Msvc,
            version: CompilerVersion::parse("19.39.33523"),
            target: None,
            raw_version_line: "Microsoft Optimizing Compiler 19.39".into(),
        };
        let old_cl = CompilerIdentity {
            kind: CompilerKind::Msvc,
            version: CompilerVersion::parse("19.20.27508"),
            target: None,
            raw_version_line: "Microsoft Optimizing Compiler 19.20".into(),
        };
        let mut report = report_for(modern_cl, lib);
        let old_caps = derive_cxx_capabilities(&old_cl);
        report.cc = Some(ToolDetection {
            path: Utf8PathBuf::from("/bin/cc"),
            identity: old_cl,
            capabilities: old_caps,
        });
        assert!(msvc_external_includes_supported(&report, false));
        assert!(!msvc_external_includes_supported(&report, true));
    }

    #[test]
    fn accepts_clang_cl_with_lib_and_rejects_it_with_gnu_ar() {
        // `clang-cl` speaks the MSVC dialect, so it pairs with
        // `lib.exe` (coherent) but not with GNU `ar` (mixed).
        let clang_cl = CompilerIdentity {
            kind: CompilerKind::ClangCl,
            version: CompilerVersion::parse("17.0.6"),
            target: None,
            raw_version_line: "clang version 17.0.6".into(),
        };
        let lib = ArchiverIdentity {
            kind: ArchiverKind::Lib,
            version: None,
            raw_version_line: "Microsoft Library Manager".into(),
        };
        let report = report_for(clang_cl.clone(), lib);
        validate_toolchain_for_backend(&make_toolchain("clang-cl", "lib.exe"), &report).unwrap();

        let gnu_ar = ArchiverIdentity {
            kind: ArchiverKind::Ar,
            version: CompilerVersion::parse("2.40"),
            raw_version_line: "GNU ar".into(),
        };
        let mixed = report_for(clang_cl, gnu_ar);
        let err =
            validate_toolchain_for_backend(&make_toolchain("clang-cl", "ar"), &mixed).unwrap_err();
        assert_matches!(
            err,
            BuildError::MixedToolchainDialects { .. },
            "clang-cl + GNU ar should be rejected as mixed-dialect, got: {err}"
        );
    }

    /// A toolchain whose only compiler is `cc` holds that compiler to
    /// the lead's checks before planning.
    #[test]
    fn a_c_only_toolchain_validates_its_c_compiler_as_the_lead() {
        let c_only = |compiler: CompilerIdentity, archiver: ArchiverIdentity, ar_spec: &str| {
            let mut toolchain = make_toolchain("cl", ar_spec);
            let mut cc = toolchain.cxx.take().unwrap();
            cc.kind = ToolKind::CCompiler;
            toolchain.cc = Some(cc);
            let mut report = report_for(compiler, archiver);
            report.cc = report.cxx.take();
            validate_toolchain_for_backend(&toolchain, &report)
        };
        let msvc = CompilerIdentity {
            kind: CompilerKind::Msvc,
            version: CompilerVersion::parse("19.40.33811"),
            target: None,
            raw_version_line: "Microsoft (R) C/C++ Optimizing Compiler".into(),
        };
        let gnu_ar = ArchiverIdentity {
            kind: ArchiverKind::Ar,
            version: CompilerVersion::parse("2.40"),
            raw_version_line: "GNU ar".into(),
        };
        let err = c_only(msvc, gnu_ar.clone(), "ar").unwrap_err();
        assert_matches!(err, BuildError::MixedToolchainDialects { .. }, "{err}");
        let unknown = CompilerIdentity {
            kind: CompilerKind::Unknown,
            version: None,
            target: None,
            raw_version_line: "mystery".into(),
        };
        let err = c_only(unknown, gnu_ar, "ar").unwrap_err();
        assert_matches!(err, BuildError::UnsupportedToolchain(_), "{err}");
    }

    #[test]
    fn rejects_mixed_dialect_toolchain() {
        // A GCC/Clang compiler with an MSVC archiver runs each tool
        // individually but cannot be driven as one dialect.
        let toolchain = make_toolchain("clang++", "lib.exe");
        let report = report_for(
            CompilerIdentity {
                kind: CompilerKind::Clang,
                version: CompilerVersion::parse("17.0.6"),
                target: None,
                raw_version_line: "clang version 17.0.6".into(),
            },
            ArchiverIdentity {
                kind: ArchiverKind::Lib,
                version: None,
                raw_version_line: "Microsoft Library Manager".into(),
            },
        );
        let err = validate_toolchain_for_backend(&toolchain, &report).unwrap_err();
        assert_matches!(
            err,
            BuildError::MixedToolchainDialects { .. },
            "expected mixed-dialect rejection, got: {err}"
        );
    }

    #[test]
    fn defers_cc_dialect_check_until_c_compiles_are_planned() {
        // A C++-only build that selects GNU `clang++` but whose
        // optional `cc` slot defaulted to MSVC `cl` must not be
        // rejected: with no planned C compile the planner never
        // invokes that `cc`.  Once a C compile is planned, the mixed
        // C/C++ dialect is a real problem and the check fires.
        let mut toolchain = make_toolchain("clang++", "ar");
        toolchain.cc = Some(ResolvedTool {
            kind: ToolKind::CCompiler,
            path: Utf8PathBuf::from("/bin/cl.exe"),
            spec: ToolSpec::Name("cl".into()),
            source: ToolSource::Default,
        });
        let cc_identity = CompilerIdentity {
            kind: CompilerKind::Msvc,
            version: CompilerVersion::parse("19.39.0"),
            target: None,
            raw_version_line: "Microsoft Optimizing Compiler".into(),
        };
        let mut report = report_for(
            CompilerIdentity {
                kind: CompilerKind::Clang,
                version: CompilerVersion::parse("17.0.6"),
                target: None,
                raw_version_line: "clang version 17.0.6".into(),
            },
            ArchiverIdentity {
                kind: ArchiverKind::Ar,
                version: CompilerVersion::parse("2.40"),
                raw_version_line: "GNU ar".into(),
            },
        );
        report.cc = Some(ToolDetection {
            path: Utf8PathBuf::from("/bin/cl.exe"),
            capabilities: derive_cxx_capabilities(&cc_identity),
            identity: cc_identity,
        });

        // The backend-shape pass never consults `cc`.
        validate_toolchain_for_backend(&toolchain, &report).unwrap();
        validate_toolchain_standards(&toolchain, &report, &requested_defaults(false)).unwrap();
        let err = validate_toolchain_standards(&toolchain, &report, &requested_defaults(true))
            .unwrap_err();
        assert_matches!(
            err,
            BuildError::MixedToolchainDialects { .. },
            "expected mixed-dialect rejection once C compiles are planned, got: {err}"
        );
    }

    /// Each language follows its own compiler, whichever leads.
    #[test]
    fn languages_follow_their_own_compiler() {
        let identity = |kind| CompilerIdentity {
            kind,
            version: CompilerVersion::parse("13.2.0"),
            target: None,
            raw_version_line: String::new(),
        };
        let report = |cc, cxx| {
            let mut report = report_for(
                identity(cxx),
                ArchiverIdentity {
                    kind: ArchiverKind::Ar,
                    version: CompilerVersion::parse("2.40"),
                    raw_version_line: "GNU ar".into(),
                },
            );
            report.cc = Some(ToolDetection {
                path: Utf8PathBuf::from("/bin/cc"),
                capabilities: derive_cxx_capabilities(&identity(cc)),
                identity: identity(cc),
            });
            report
        };
        let (gcc, clang) = (CompilerKind::Gcc, CompilerKind::Clang);
        assert_eq!(gcc_languages(&report(gcc, clang)), [SourceLanguage::C]);
        assert_eq!(gcc_languages(&report(clang, gcc)), [SourceLanguage::Cxx]);
        assert!(gcc_languages(&report(clang, clang)).is_empty());
        let report = report(CompilerKind::ClangCl, CompilerKind::Msvc);
        assert_eq!(clang_cl_languages(&report), [SourceLanguage::C]);
        assert!(gcc_languages(&report).is_empty());
    }

    #[test]
    fn rejects_unknown_compiler_clearly() {
        let toolchain = make_toolchain("custom-cxx", "ar");
        let report = report_for(
            CompilerIdentity::unknown("???"),
            ArchiverIdentity {
                kind: ArchiverKind::Ar,
                version: None,
                raw_version_line: "GNU ar".into(),
            },
        );
        let err = validate_toolchain_for_backend(&toolchain, &report).unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("could not be identified"),
            "expected unknown-compiler error, got: {message}"
        );
    }

    #[test]
    fn c_source_detection_is_scoped_to_the_selected_closure() {
        use cabin_core::{Package, PackageName, Target, TargetKind, TargetName};
        use cabin_workspace::{PackageKind, WorkspacePackage};

        fn pkg(name: &str, source: &str) -> WorkspacePackage {
            let target = Target {
                name: TargetName::new("lib").unwrap(),
                kind: TargetKind::Library,
                sources: vec![Utf8PathBuf::from(source)],
                include_dirs: Vec::new(),
                defines: Vec::new(),
                deps: Vec::new(),
                required_features: Vec::new(),
                language: cabin_core::LanguageStandardSettings {
                    c_standard: Some(StandardDeclaration::Declared(CStandard::C11)),
                    cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx17)),
                    ..Default::default()
                },
                links: None,
                interface_defines: Vec::new(),
                conditional_sources: Vec::new(),
                conditional_interface_defines: Vec::new(),
                instruction_sets: std::collections::BTreeMap::new(),
                fp_contract: None,
                float_store: false,
                strict_aliasing: true,
                wrapv: false,
                objc_arc: false,
                header_units: std::collections::BTreeMap::new(),
                pch: cabin_core::PrecompiledHeaders::default(),
            };
            let package = Package::new(
                PackageName::new(name).unwrap(),
                semver::Version::parse("0.1.0").unwrap(),
                vec![target],
                Vec::new(),
            )
            .unwrap();
            let dir = std::path::PathBuf::from("/tmp").join(name);
            WorkspacePackage {
                package,
                manifest_path: dir.join("cabin.toml"),
                manifest_dir: dir,
                inherits_from: None,
                deps: Vec::new(),
                kind: PackageKind::Local,
            }
        }

        // Package 0 carries a C source; package 1 is C++-only.
        let graph = PackageGraph {
            root_manifest_path: std::path::PathBuf::from("/tmp/cabin.toml"),
            root_dir: std::path::PathBuf::from("/tmp"),
            is_workspace_root: true,
            root_package: None,
            root_settings: Default::default(),
            primary_packages: vec![0, 1],
            default_members: vec![0, 1],
            excluded_members: Vec::new(),
            packages: vec![pkg("with_c", "a.c"), pkg("cpp_only", "b.cc")],
        };

        // Selecting only the C++-only package must not observe the
        // sibling's `.c` source.
        let standards = HashMap::new();
        let no_dev = BTreeSet::new();
        let cpp_only =
            collect_requested_standards(&graph, &BTreeSet::from([1usize]), &standards, &no_dev);
        assert!(!cpp_only.has_c_sources());
        assert_eq!(cpp_only.cxx, BTreeSet::from([CxxStandard::Cxx17]));
        // Selecting the C package, or the whole workspace, does.
        let with_c =
            collect_requested_standards(&graph, &BTreeSet::from([0usize]), &standards, &no_dev);
        assert!(with_c.has_c_sources());
        assert_eq!(with_c.c, BTreeSet::from([CStandard::C11]));
        let both = collect_requested_standards(
            &graph,
            &BTreeSet::from([0usize, 1usize]),
            &standards,
            &no_dev,
        );
        assert!(both.has_c_sources());
    }

    #[test]
    fn requested_standards_skip_dev_only_targets_unless_activated() {
        use cabin_core::{
            CxxStandard, LanguageStandardSettings, Package, PackageName, Target, TargetKind,
            TargetName,
        };
        use cabin_workspace::{PackageKind, WorkspacePackage};

        let test_target = Target {
            name: TargetName::new("t").unwrap(),
            kind: TargetKind::Test,
            sources: vec![Utf8PathBuf::from("t.cc")],
            include_dirs: Vec::new(),
            defines: Vec::new(),
            deps: Vec::new(),
            required_features: Vec::new(),
            language: LanguageStandardSettings {
                cxx_standard: Some(StandardDeclaration::Declared(CxxStandard::Cxx20)),
                ..Default::default()
            },
            links: None,
            interface_defines: Vec::new(),
            conditional_sources: Vec::new(),
            conditional_interface_defines: Vec::new(),
            instruction_sets: std::collections::BTreeMap::new(),
            fp_contract: None,
            float_store: false,
            strict_aliasing: true,
            wrapv: false,
            objc_arc: false,
            header_units: std::collections::BTreeMap::new(),
            pch: cabin_core::PrecompiledHeaders::default(),
        };
        let package = Package::new(
            PackageName::new("demo").unwrap(),
            semver::Version::parse("0.1.0").unwrap(),
            vec![test_target],
            Vec::new(),
        )
        .unwrap();
        let dir = std::path::PathBuf::from("/tmp/demo");
        let graph = PackageGraph {
            root_manifest_path: dir.join("cabin.toml"),
            root_dir: dir.clone(),
            is_workspace_root: false,
            root_package: Some(0),
            root_settings: Default::default(),
            primary_packages: vec![0],
            default_members: vec![0],
            excluded_members: Vec::new(),
            packages: vec![WorkspacePackage {
                package,
                manifest_path: dir.join("cabin.toml"),
                manifest_dir: dir,
                inherits_from: None,
                deps: Vec::new(),
                kind: PackageKind::Local,
            }],
        };
        let standards = HashMap::new();
        // `cabin build` (no dev activation): the test target's c++20
        // does not gate the build.
        let plain = collect_requested_standards(
            &graph,
            &BTreeSet::from([0usize]),
            &standards,
            &BTreeSet::new(),
        );
        assert!(plain.cxx.is_empty());
        // `cabin test` activates the package's dev targets.
        let dev = collect_requested_standards(
            &graph,
            &BTreeSet::from([0usize]),
            &standards,
            &BTreeSet::from(["demo".to_owned()]),
        );
        assert_eq!(dev.cxx, BTreeSet::from([CxxStandard::Cxx20]));
    }

    #[test]
    fn standards_validation_rejects_unsupported_requested_standard() {
        use cabin_core::CxxStandard;
        let toolchain = make_toolchain("cl.exe", "lib.exe");
        let report = report_for(
            CompilerIdentity {
                kind: CompilerKind::Msvc,
                version: CompilerVersion::parse("19.39.33523"),
                target: None,
                raw_version_line: "Microsoft Optimizing Compiler 19.39".into(),
            },
            ArchiverIdentity {
                kind: ArchiverKind::Lib,
                version: None,
                raw_version_line: "Microsoft Library Manager".into(),
            },
        );
        // The backend shape is fine, and the default request passes...
        validate_toolchain_for_backend(&toolchain, &report).unwrap();
        validate_toolchain_standards(&toolchain, &report, &requested_defaults(false)).unwrap();
        // ...but a planned c++23 compile is rejected: this cl
        // predates the flag.
        let err = validate_toolchain_standards(
            &toolchain,
            &report,
            &requested(&[], &[CxxStandard::Cxx23]),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("c++23"),
            "expected the offending standard to be named, got: {err}"
        );
    }

    /// Before 19.30 `cl`'s default `/fp:precise` may contract, so a
    /// compile with `fp-contract = "off"` is refused; the C and the
    /// C++ compiler are each held to it for their own compiles.
    #[test]
    fn fp_contract_off_needs_cl_19_30() {
        let identity = |kind, version: &str| CompilerIdentity {
            kind,
            version: CompilerVersion::parse(version),
            target: None,
            raw_version_line: format!("version {version}"),
        };
        let check_with = |requested: RequestedStandards, cc: CompilerIdentity, cxx| {
            let mut toolchain = make_toolchain("cl.exe", "lib.exe");
            toolchain.cc = Some(ResolvedTool {
                kind: ToolKind::CCompiler,
                path: Utf8PathBuf::from("/bin/cl.exe"),
                spec: ToolSpec::Name("cl.exe".into()),
                source: ToolSource::Default,
            });
            let lib = ArchiverIdentity {
                kind: ArchiverKind::Lib,
                version: None,
                raw_version_line: "Microsoft Library Manager".into(),
            };
            let mut report = report_for(cxx, lib);
            report.cc = Some(ToolDetection {
                path: Utf8PathBuf::from("/bin/cl.exe"),
                capabilities: derive_cxx_capabilities(&cc),
                identity: cc,
            });
            validate_toolchain_standards(&toolchain, &report, &requested)
        };
        let check = |language, cc, cxx| {
            let mut requested = requested_defaults(true);
            requested.fp_contract_off.push(language);
            check_with(requested, cc, cxx)
        };
        let old = || identity(CompilerKind::Msvc, "19.29.30133");
        let new = || identity(CompilerKind::Msvc, "19.30.30705");
        for (language, label) in [(SourceLanguage::C, "C"), (SourceLanguage::Cxx, "C++")] {
            let (cc, cxx) = match language {
                SourceLanguage::C => (old(), new()),
                SourceLanguage::Cxx => (new(), old()),
            };
            let err = check(language, cc.clone(), cxx.clone()).unwrap_err();
            assert_matches!(err, BuildError::UnsupportedToolchain(_), "{err}");
            let message = err.to_string();
            for part in [
                &format!("selected {label} compiler `cl.exe`"),
                "fp-contract = \"off\"",
                "19.29.30133",
                "19.30",
            ] {
                assert!(message.contains(part), "{part}: {message}");
            }
            // The other language's compiler is not held to it.
            let other = match language {
                SourceLanguage::C => SourceLanguage::Cxx,
                SourceLanguage::Cxx => SourceLanguage::C,
            };
            check(other, cc, cxx).unwrap();
            check(language, new(), new()).unwrap();
            // `clang-cl` takes a flag; an unparsed `cl` version passes,
            // as it does the `/std:` checks.
            let clang_cl = || identity(CompilerKind::ClangCl, "13.0.0");
            check(language, clang_cl(), clang_cl()).unwrap();
            check(
                language,
                identity(CompilerKind::Msvc, ""),
                identity(CompilerKind::Msvc, ""),
            )
            .unwrap();
        }
        // A `cl` too old for a `/std:` too names the higher floor.
        let older = || identity(CompilerKind::Msvc, "19.27.29112");
        for (language, cc, cxx) in [
            (SourceLanguage::C, older(), new()),
            (SourceLanguage::Cxx, new(), older()),
        ] {
            let mut requested = requested(&[CStandard::C11], &[CxxStandard::Cxx20]);
            requested.fp_contract_off.push(language);
            let err = check_with(requested, cc, cxx).unwrap_err();
            assert!(err.to_string().contains("19.30"), "{err}");
        }
    }
}
