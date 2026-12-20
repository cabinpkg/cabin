//! Agreement between the platform a command builds for and the
//! platform its detected compilers build for.

use cabin_core::{
    CompilerCapabilities, CompilerIdentity, CompilerKind, TargetPlatform, ToolDetection,
    ToolchainDetectionReport,
};
use thiserror::Error;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;

use crate::detect::{RunError, ToolRunner, first_non_empty_line};

/// How the compilers reach the requested platform.
#[derive(Debug, Default)]
pub struct CompilerTargets {
    /// The triple every Clang-family compile, assemble, and link
    /// command passes as `--target=`; `None` for a native build and
    /// for compilers whose target is fixed.
    pub clang_target: Option<String>,
    /// Native builds only: a compiler that builds for another machine
    /// than the build machine whose `cfg(...)` conditions apply.
    pub warnings: Vec<String>,
}

/// A compiler that cannot build for the requested `--target`.
#[derive(Debug, Error)]
pub enum CompilerTargetError {
    #[error("{compiler} builds for {actual}, but `--target` requests {requested}")]
    Mismatch {
        compiler: String,
        actual: String,
        requested: String,
    },
    #[error(
        "cannot tell which platform {compiler} builds for; `--target` needs Clang, GCC, MSVC, or clang-cl"
    )]
    Unknown { compiler: String },
    #[error(
        "`--target` needs the C and C++ compilers from one family, but the C compiler is {cc} and the C++ compiler is {cxx}"
    )]
    MixedFamilies { cc: CompilerKind, cxx: CompilerKind },
    #[error("failed to ask {compiler} for its target")]
    Probe {
        compiler: String,
        #[source]
        source: RunError,
    },
}

/// Check the detected compilers against `platform`.
///
/// With `cross` (a `--target` build), Clang and Apple Clang build the
/// triple by construction, because every command they run passes
/// `--target=`; GCC, MSVC, and clang-cl build a fixed target - GCC's
/// `-dumpmachine`, the others' banner - that must name the same
/// machine.  Without `cross`, a banner naming another machine is a
/// warning: `cfg(...)` conditions still evaluate for the build machine.
///
/// # Errors
/// Returns [`CompilerTargetError`] in a `--target` build whose
/// compilers mix families, report another machine, report nothing
/// classifiable, or fail the `-dumpmachine` probe.
pub fn check_compiler_targets(
    report: &ToolchainDetectionReport,
    platform: &TargetPlatform,
    cross: bool,
    runner: &dyn ToolRunner,
) -> Result<CompilerTargets, CompilerTargetError> {
    let is_clang = |kind| matches!(kind, CompilerKind::Clang | CompilerKind::AppleClang);
    if !cross {
        let warnings = report
            .cxx
            .iter()
            .chain(&report.cc)
            .filter_map(|compiler| {
                let actual = banner_target(&compiler.identity)?;
                (!host_target_matches(
                    &actual,
                    platform,
                    compiler.identity.kind,
                    cfg!(target_endian = "big"),
                ))
                .then(|| {
                    format!(
                        "{} builds for {}, not the build machine {}; `cfg(...)` conditions evaluate for the build machine unless `--target` names the compiler's platform",
                        compiler.path, actual.target, platform.target
                    )
                })
            })
            .collect();
        return Ok(CompilerTargets {
            clang_target: None,
            warnings,
        });
    }
    if let (Some(cc), Some(cxx)) = (&report.cc, &report.cxx)
        && is_clang(cc.identity.kind) != is_clang(cxx.identity.kind)
    {
        return Err(CompilerTargetError::MixedFamilies {
            cc: cc.identity.kind,
            cxx: cxx.identity.kind,
        });
    }
    if is_clang(report.lead().identity.kind) {
        return Ok(CompilerTargets {
            clang_target: Some(platform.target.clone()),
            warnings: Vec::new(),
        });
    }
    check_fixed_compilers(
        report,
        platform,
        |compiler| {
            reported_target(compiler, runner)
                .map_err(|source| CompilerTargetError::Probe {
                    compiler: compiler.path.to_string(),
                    source,
                })?
                .ok_or_else(|| CompilerTargetError::Unknown {
                    compiler: compiler.path.to_string(),
                })
        },
        |compiler, actual| CompilerTargetError::Mismatch {
            compiler: compiler.path.to_string(),
            actual,
            requested: platform.target.clone(),
        },
    )?;
    Ok(CompilerTargets::default())
}

type Compiler = ToolDetection<CompilerIdentity, CompilerCapabilities>;

verus! {

/// Byte order in the architecture component, before the first dash.
/// Only spellings normalized to a common arch need distinguishing.
spec fn big_endian_spelling(triple: Seq<u8>, bare_b: bool) -> bool {
    let arch = match triple.index_of_first(b'-') {
        Some(i) => triple.take(i),
        None => triple,
    };
    ||| arch =~= b"powerpc64"@ || arch =~= b"ppc64"@
    ||| arch =~= b"mips"@ || arch =~= b"mips64"@
    ||| (b"armv"@.is_prefix_of(arch) || b"thumbv"@.is_prefix_of(arch))
        && (if bare_b { arch.last() == b'b' } else { b"eb"@.is_suffix_of(arch) })
    ||| b"riscv32be"@.is_prefix_of(arch) || b"riscv64be"@.is_prefix_of(arch)
}

spec fn same_fixed_target(actual: TargetPlatform, requested: TargetPlatform) -> bool {
    &&& actual.arch@ == requested.arch@
    &&& actual.os@ == requested.os@
    &&& actual.env@ != "unknown"@ && requested.env@ != "unknown"@ ==>
        actual.env@ == requested.env@
    &&& big_endian_spelling(vstd::utf8::encode_utf8(actual.target@), true)
        == big_endian_spelling(vstd::utf8::encode_utf8(requested.target@), true)
}

#[verifier::prophetic]
spec fn accepts<E, P: Fn(&Compiler) -> Result<TargetPlatform, E>>(
    slot: Option<Compiler>, target: TargetPlatform, probe: P,
) -> bool {
    slot matches Some(c) ==> exists|actual: TargetPlatform|
        #[trigger] probe.ensures((&c,), Ok(actual)) && same_fixed_target(actual, target)
}

#[verifier::prophetic]
spec fn rejects<E, P, M>(
    slot: Option<Compiler>, target: TargetPlatform, probe: P, mismatch: M, error: E,
) -> bool where
    P: Fn(&Compiler) -> Result<TargetPlatform, E>,
    M: Fn(&Compiler, String) -> E,
{
    slot matches Some(c) && (probe.ensures((&c,), Err(error))
        || exists|actual: TargetPlatform|
            #[trigger] probe.ensures((&c,), Ok(actual)) && !same_fixed_target(actual, target)
                && mismatch.ensures((&c, actual.target), error))
}

/// The probe supplies a parsed platform or a diagnostic for each compiler.
/// Check the C++ compiler first and stop at the first failed probe or mismatch.
fn check_fixed_compilers<E, P, M>(
    report: &ToolchainDetectionReport, target: &TargetPlatform, probe: P, mismatch: M,
) -> (r: Result<(), E>) where
    P: Fn(&Compiler) -> Result<TargetPlatform, E> + Copy,
    M: Fn(&Compiler, String) -> E + Copy,
    requires
        forall|c: &Compiler| probe.requires((c,)),
        forall|c: &Compiler, name: String| mismatch.requires((c, name)),
    ensures
        r is Ok ==> accepts(report.cxx, *target, probe) && accepts(report.cc, *target, probe),
        r matches Err(error) ==> rejects(report.cxx, *target, probe, mismatch, error)
            || accepts(report.cxx, *target, probe) && rejects(report.cc, *target, probe, mismatch, error),
{
    let check = |slot: &Option<Compiler>| -> (answer: Result<(), E>)
        ensures
            answer is Ok ==> accepts(*slot, *target, probe),
            answer matches Err(error) ==> rejects(*slot, *target, probe, mismatch, error),
    {
        if let Some(compiler) = slot {
            let actual = probe(compiler)?;
            if !fixed_target_matches(&actual, target) {
                return Err(mismatch(compiler, actual.target));
            }
        }
        Ok(())
    };
    check(&report.cxx)?;
    check(&report.cc)
}

/// Cabin's synthetic host triple uses `powerpc64` for both byte orders.
/// Compare against Cabin's own byte order for such pairs. The host's
/// `env` is a guess (`gnu` on every Linux).
fn host_target_matches(
    actual: &TargetPlatform, host: &TargetPlatform, kind: CompilerKind, host_big: bool,
) -> (ok: bool)
    ensures ok == ({
        let arch = host.arch@;
        let bare_b = kind is Gcc && (host.os@ == "linux"@ || host.os@ == "freebsd"@);
        &&& actual.arch@ == arch
        &&& actual.os@ == host.os@
        &&& (arch == "arm"@ || arch == "mips"@ || arch == "mips64"@ || arch == "powerpc64"@
            || arch == "riscv32"@ || arch == "riscv64"@)
            ==> big_endian_spelling(vstd::utf8::encode_utf8(actual.target@), bare_b) == host_big
    }),
{
    // GCC's config.gcc accepts arm*b on Linux and FreeBSD. LLVM's
    // parseArchEndian and GCC on NetBSD require the suffix eb.
    let bare_b = matches!(kind, CompilerKind::Gcc)
        && (host.os.as_str() == "linux" || host.os.as_str() == "freebsd");
    let arch = host.arch.as_str();
    let paired = arch == "arm" || arch == "mips" || arch == "mips64" || arch == "powerpc64"
        || arch == "riscv32" || arch == "riscv64";
    actual.arch == host.arch && actual.os == host.os
        && (!paired || big_endian(&actual.target, bare_b) == host_big)
}

fn fixed_target_matches(actual: &TargetPlatform, requested: &TargetPlatform) -> (ok: bool)
    ensures ok == same_fixed_target(*actual, *requested),
{
    // shortcut: compare explicit triples using GCC's Linux convention
    // for armv7b until a fixed driver reports it with another meaning.
    actual.same_machine(requested)
        && big_endian(&actual.target, true) == big_endian(&requested.target, true)
}

/// Whether a triple spells the big-endian half of an architecture
/// whose two byte orders share one `arch`, which `same_machine`
/// therefore cannot tell apart: `powerpc64` is `ppc64` and `ppc64le`,
/// `mips` is `mips` and `mipsel`, `mips64` is `mips64` and `mips64el`,
/// `arm` is `armv7` and `armv7eb` or `armv7b`, `riscv64` is `riscv64`
/// and `riscv64be`.
fn big_endian(triple: &str, bare_b: bool) -> (big: bool)
    ensures big == big_endian_spelling(triple.spec_bytes(), bare_b),
{
    let bytes = triple.as_bytes();
    let dash = bytes.iter().position(|b: &u8| -> (yes: bool)
        ensures yes == (*b == b'-'),
    { *b == b'-' });
    proof {
        bytes@.index_of_first_ensures(b'-');
    }
    let arch = match dash {
        Some(i) => {
            assert(bytes@.contains(b'-'));
            bytes.split_at(i).0
        },
        None => bytes,
    };
    arch == b"powerpc64" || arch == b"ppc64" || arch == b"mips" || arch == b"mips64"
        || ((arch.starts_with(b"armv") || arch.starts_with(b"thumbv"))
            && if bare_b { arch.last() == Some(&b'b') } else { arch.ends_with(b"eb") })
        || arch.starts_with(b"riscv32be")
        || arch.starts_with(b"riscv64be")
}

} // verus!

/// A toolchain that cannot build `[build-dependencies]` for the build
/// machine beside a `--target` build.
#[derive(Debug, Error)]
pub enum BuildMachineToolchainError {
    #[error(
        "`[build-dependencies]` cannot build for the build machine {build_machine} next to an MSVC-style build for {target}: both would link against the one `LIB` environment"
    )]
    SharedLib {
        build_machine: String,
        target: String,
    },
    #[error(
        "`[build-dependencies]` build for the build machine with {compiler}, whose command-line dialect differs from {target_compiler}'s; one build cannot mix MSVC-style and GCC-style compilers, so set HOST_CC, HOST_CXX, and HOST_AR to build-machine tools of the target's style"
    )]
    MixedDialects {
        compiler: String,
        target_compiler: String,
    },
    #[error(
        "{compiler} builds for {actual}, not the build machine {build_machine} that `[build-dependencies]` build for; set HOST_CC, HOST_CXX, and HOST_AR to the build machine's tools"
    )]
    Mismatch {
        compiler: String,
        actual: String,
        build_machine: String,
    },
    #[error("failed to ask {compiler} for its target")]
    Probe {
        compiler: String,
        #[source]
        source: RunError,
    },
}

/// Refuse `[build-dependencies]` beside an MSVC-style build for another
/// machine, before resolving their toolchain: MSVC-style links find
/// their libraries through `LIB`, and the whole Ninja run gets one
/// environment.
///
/// # Errors
/// Returns [`BuildMachineToolchainError::SharedLib`] when `target`'s
/// lead compiler speaks the MSVC dialect and `platform` is another
/// machine than `build_machine`.
pub fn check_build_machine_beside(
    target: &ToolchainDetectionReport,
    platform: &TargetPlatform,
    build_machine: &TargetPlatform,
) -> Result<(), BuildMachineToolchainError> {
    if lib_conflict(target.lead().identity.kind, platform, build_machine) {
        return Err(BuildMachineToolchainError::SharedLib {
            build_machine: build_machine.target.clone(),
            target: platform.target.clone(),
        });
    }
    Ok(())
}

verus! {

spec fn msvc(kind: CompilerKind) -> bool {
    kind is Msvc || kind is ClangCl
}

fn lib_conflict(
    target: CompilerKind,
    platform: &TargetPlatform,
    build_machine: &TargetPlatform,
) -> (conflict: bool)
    ensures
        conflict == (msvc(target)
            && (platform.arch@ != build_machine.arch@ || platform.os@ != build_machine.os@)),
{
    target.speaks_msvc_dialect()
        && (platform.arch != build_machine.arch || platform.os != build_machine.os)
}

fn same_dialect(compiler: CompilerKind, target: CompilerKind) -> (same: bool)
    ensures
        same == (msvc(compiler) == msvc(target)),
{
    compiler.speaks_msvc_dialect() == target.speaks_msvc_dialect()
}

} // verus!

/// Check the toolchain `report` resolved for `[build-dependencies]`
/// beside a `--target` build whose toolchain is `target`.
/// `build.ninja` holds one dialect's rules, so both speak one dialect.
/// The build-machine plan passes Clang no `--target=`, so every
/// compiler must already build for the build machine: GCC's
/// `-dumpmachine`, the others' banner. As in a native build, compare
/// `arch` and `os`, including byte order for architectures with one
/// name for both orders. A compiler naming no target passes.
///
/// # Errors
/// Returns [`BuildMachineToolchainError`] when the dialects differ, a
/// compiler builds for another machine, or `-dumpmachine` fails.
pub fn check_build_machine_compilers(
    report: &ToolchainDetectionReport,
    target: &ToolchainDetectionReport,
    build_machine: &TargetPlatform,
    runner: &dyn ToolRunner,
) -> Result<(), BuildMachineToolchainError> {
    if !same_dialect(report.lead().identity.kind, target.lead().identity.kind) {
        return Err(BuildMachineToolchainError::MixedDialects {
            compiler: report.lead().path.to_string(),
            target_compiler: target.lead().path.to_string(),
        });
    }
    for compiler in report.cxx.iter().chain(&report.cc) {
        let name = compiler.path.to_string();
        let actual = reported_target(compiler, runner).map_err(|source| {
            BuildMachineToolchainError::Probe {
                compiler: name.clone(),
                source,
            }
        })?;
        if let Some(actual) = actual
            && !host_target_matches(
                &actual,
                build_machine,
                compiler.identity.kind,
                cfg!(target_endian = "big"),
            )
        {
            return Err(BuildMachineToolchainError::Mismatch {
                compiler: name,
                actual: actual.target,
                build_machine: build_machine.target.clone(),
            });
        }
    }
    Ok(())
}

/// The platform `compiler` builds for without `--target=`: GCC's
/// `-dumpmachine`, the others' banner; `None` when it cannot tell.
fn reported_target(
    compiler: &ToolDetection<CompilerIdentity, CompilerCapabilities>,
    runner: &dyn ToolRunner,
) -> Result<Option<TargetPlatform>, RunError> {
    Ok(match compiler.identity.kind {
        CompilerKind::Gcc => {
            let output = runner.run(compiler.path.as_std_path(), &["-dumpmachine"])?;
            TargetPlatform::from_triple(&first_non_empty_line(&output.stdout)).ok()
        }
        _ => banner_target(&compiler.identity),
    })
}

fn banner_target(identity: &CompilerIdentity) -> Option<TargetPlatform> {
    TargetPlatform::from_triple(identity.target.as_deref()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::test_support::FakeRunner;
    use cabin_core::{ArchiverIdentity, ArchiverKind};
    use std::assert_matches;

    fn compiler(
        kind: CompilerKind,
        path: &str,
        target: Option<&str>,
    ) -> ToolDetection<CompilerIdentity, CompilerCapabilities> {
        let identity = CompilerIdentity {
            kind,
            version: None,
            target: target.map(str::to_owned),
            raw_version_line: String::new(),
        };
        ToolDetection {
            path: path.into(),
            capabilities: cabin_core::derive_cxx_capabilities(&identity),
            identity,
        }
    }

    fn report(
        cxx: ToolDetection<CompilerIdentity, CompilerCapabilities>,
        cc: Option<ToolDetection<CompilerIdentity, CompilerCapabilities>>,
    ) -> ToolchainDetectionReport {
        let ar = ArchiverIdentity {
            kind: ArchiverKind::Ar,
            version: None,
            raw_version_line: String::new(),
        };
        ToolchainDetectionReport {
            cxx: Some(cxx),
            cc,
            ar: ToolDetection {
                path: "/bin/ar".into(),
                capabilities: cabin_core::derive_ar_capabilities(&ar),
                identity: ar,
            },
        }
    }

    fn linux_arm64() -> TargetPlatform {
        TargetPlatform::from_triple("aarch64-unknown-linux-gnu").unwrap()
    }

    #[test]
    fn clang_builds_the_requested_triple() {
        let report = report(
            compiler(
                CompilerKind::Clang,
                "/bin/clang++",
                Some("x86_64-pc-linux-gnu"),
            ),
            Some(compiler(
                CompilerKind::Clang,
                "/bin/clang",
                Some("x86_64-pc-linux-gnu"),
            )),
        );
        let targets =
            check_compiler_targets(&report, &linux_arm64(), true, &FakeRunner::new()).unwrap();
        assert_eq!(
            targets.clang_target.as_deref(),
            Some("aarch64-unknown-linux-gnu")
        );
    }

    #[test]
    fn gcc_must_report_the_requested_machine() {
        let report = report(compiler(CompilerKind::Gcc, "/bin/g++", None), None);
        let runner =
            FakeRunner::new().with("/bin/g++", &["-dumpmachine"], "aarch64-linux-gnu\n", "", 0);
        let targets = check_compiler_targets(&report, &linux_arm64(), true, &runner).unwrap();
        assert_eq!(targets.clang_target, None);

        let runner =
            FakeRunner::new().with("/bin/g++", &["-dumpmachine"], "x86_64-linux-gnu\n", "", 0);
        let err = check_compiler_targets(&report, &linux_arm64(), true, &runner).unwrap_err();
        assert_matches!(
            &err,
            CompilerTargetError::Mismatch { actual, .. } if actual == "x86_64-linux-gnu",
            "{err}"
        );
    }

    #[test]
    fn cross_checks_c_even_when_cxx_matches() {
        let report = report(
            compiler(CompilerKind::Gcc, "/bin/g++", None),
            Some(compiler(CompilerKind::Gcc, "/bin/gcc", None)),
        );
        let runner = FakeRunner::new()
            .with("/bin/g++", &["-dumpmachine"], "aarch64-linux-gnu\n", "", 0)
            .with("/bin/gcc", &["-dumpmachine"], "x86_64-linux-gnu\n", "", 0);
        assert_matches!(
            check_compiler_targets(&report, &linux_arm64(), true, &runner),
            Err(CompilerTargetError::Mismatch { compiler, actual, requested })
                if compiler == "/bin/gcc" && actual == "x86_64-linux-gnu"
                    && requested == "aarch64-unknown-linux-gnu"
        );
    }

    #[test]
    fn msvc_must_report_the_requested_machine() {
        let msvc = report(
            compiler(
                CompilerKind::Msvc,
                "/vc/cl.exe",
                Some("x86_64-pc-windows-msvc"),
            ),
            None,
        );
        let arm64 = TargetPlatform::from_triple("aarch64-pc-windows-msvc").unwrap();
        assert_matches!(
            check_compiler_targets(&msvc, &arm64, true, &FakeRunner::new()),
            Err(CompilerTargetError::Mismatch { .. })
        );
        let x64 = TargetPlatform::from_triple("x86_64-pc-windows-msvc").unwrap();
        check_compiler_targets(&msvc, &x64, true, &FakeRunner::new()).unwrap();
    }

    #[test]
    fn gcc_must_report_the_requested_byte_order() {
        for (reported, requested, builds) in [
            ("powerpc64le-linux-gnu", "ppc64le-unknown-linux-gnu", true),
            (
                "powerpc64le-linux-gnu",
                "powerpc64-unknown-linux-gnu",
                false,
            ),
            ("powerpc64-linux-gnu", "ppc64-unknown-linux-gnu", true),
            (
                "powerpc64-linux-gnu",
                "powerpc64le-unknown-linux-gnu",
                false,
            ),
            ("mips-linux-gnu", "mips-unknown-linux-gnu", true),
            ("mipsel-linux-gnu", "mips-unknown-linux-gnu", false),
            (
                "mips64el-linux-gnuabi64",
                "mips64el-unknown-linux-gnuabi64",
                true,
            ),
            (
                "mips64el-linux-gnuabi64",
                "mips64-unknown-linux-gnuabi64",
                false,
            ),
            ("arm-linux-gnueabi", "armv7-unknown-linux-gnueabi", true),
            ("arm-linux-gnueabi", "armv7eb-unknown-linux-gnueabi", false),
            (
                "arm-linux-gnueabi",
                "thumbv7eb-unknown-linux-gnueabi",
                false,
            ),
            (
                "armv7eb-unknown-linux-gnueabi",
                "armv7b-unknown-linux-gnueabi",
                true,
            ),
            (
                "armv7b-unknown-linux-gnueabi",
                "armv7-unknown-linux-gnueabi",
                false,
            ),
            ("riscv64-linux-gnu", "riscv64gc-unknown-linux-gnu", true),
            ("riscv64-linux-gnu", "riscv64be-unknown-linux-gnu", false),
            ("riscv32be-unknown-elf", "riscv32-unknown-elf", false),
        ] {
            let gcc = report(compiler(CompilerKind::Gcc, "/x/g++", None), None);
            let runner = FakeRunner::new().with(
                "/x/g++",
                &["-dumpmachine"],
                &format!("{reported}\n"),
                "",
                0,
            );
            let platform = TargetPlatform::from_triple(requested).unwrap();
            let checked = check_compiler_targets(&gcc, &platform, true, &runner);
            if builds {
                checked.unwrap();
            } else {
                assert_matches!(
                    checked,
                    Err(CompilerTargetError::Mismatch { .. }),
                    "{reported} for {requested}"
                );
            }
        }
    }

    #[test]
    fn mingw_and_msvc_do_not_build_each_others_abi() {
        let mingw = TargetPlatform::from_triple("x86_64-w64-mingw32").unwrap();
        let msvc = TargetPlatform::from_triple("x86_64-pc-windows-msvc").unwrap();
        let gcc = report(compiler(CompilerKind::Gcc, "/mingw/g++", None), None);
        let runner = FakeRunner::new().with(
            "/mingw/g++",
            &["-dumpmachine"],
            "x86_64-w64-mingw32\n",
            "",
            0,
        );
        check_compiler_targets(&gcc, &mingw, true, &runner).unwrap();
        assert_matches!(
            check_compiler_targets(&gcc, &msvc, true, &runner),
            Err(CompilerTargetError::Mismatch { .. })
        );
        let cl = report(
            compiler(
                CompilerKind::Msvc,
                "/vc/cl.exe",
                Some("x86_64-pc-windows-msvc"),
            ),
            None,
        );
        assert_matches!(
            check_compiler_targets(&cl, &mingw, true, &FakeRunner::new()),
            Err(CompilerTargetError::Mismatch { .. })
        );
    }

    #[test]
    fn cross_rejects_mixed_and_unknown_compilers() {
        let mixed = report(
            compiler(CompilerKind::Clang, "/bin/clang++", None),
            Some(compiler(CompilerKind::Gcc, "/bin/gcc", None)),
        );
        assert_matches!(
            check_compiler_targets(&mixed, &linux_arm64(), true, &FakeRunner::new()),
            Err(CompilerTargetError::MixedFamilies { .. })
        );
        let unknown = report(compiler(CompilerKind::Unknown, "/bin/c++", None), None);
        assert_matches!(
            check_compiler_targets(&unknown, &linux_arm64(), true, &FakeRunner::new()),
            Err(CompilerTargetError::Unknown { .. })
        );
    }

    #[test]
    fn build_machine_checks_use_the_lead_compiler_before_probing() {
        let mut target = report(compiler(CompilerKind::ClangCl, "clang-cl", None), None);
        target.cc = target.cxx.take();
        let windows = TargetPlatform::from_triple("aarch64-pc-windows-msvc").unwrap();
        let linux = linux_arm64();
        assert_matches!(
            check_build_machine_beside(&target, &windows, &linux),
            Err(BuildMachineToolchainError::SharedLib { build_machine, target })
                if build_machine == linux.target && target == windows.target
        );
        check_build_machine_beside(&target, &windows, &windows).unwrap();

        let host = report(compiler(CompilerKind::Gcc, "g++", None), None);
        assert_matches!(
            check_build_machine_compilers(&host, &target, &windows, &FakeRunner::new()),
            Err(BuildMachineToolchainError::MixedDialects { compiler, target_compiler })
                if compiler == "g++" && target_compiler == "clang-cl"
        );
    }

    #[test]
    fn build_machine_compilers_must_build_for_the_build_machine() {
        let target = report(compiler(CompilerKind::Gcc, "/bin/riscv64-g++", None), None);
        let gcc = report(compiler(CompilerKind::Gcc, "/bin/g++", None), None);
        let runner =
            FakeRunner::new().with("/bin/g++", &["-dumpmachine"], "aarch64-linux-gnu\n", "", 0);
        check_build_machine_compilers(&gcc, &target, &linux_arm64(), &runner).unwrap();
        let runner =
            FakeRunner::new().with("/bin/g++", &["-dumpmachine"], "riscv64-linux-gnu\n", "", 0);
        assert_matches!(
            check_build_machine_compilers(&gcc, &target, &linux_arm64(), &runner),
            Err(BuildMachineToolchainError::Mismatch { actual, .. }) if actual == "riscv64-linux-gnu"
        );
        // The build-machine plan passes Clang no `--target=`.
        let clang = report(
            compiler(
                CompilerKind::Clang,
                "/bin/clang++",
                Some("x86_64-pc-linux-gnu"),
            ),
            None,
        );
        assert_matches!(
            check_build_machine_compilers(&clang, &target, &linux_arm64(), &FakeRunner::new()),
            Err(BuildMachineToolchainError::Mismatch { .. })
        );
    }

    #[test]
    fn build_machine_compilers_must_agree_on_byte_order() {
        // Both PowerPC64 hosts have the same TargetPlatform::current() label.
        let machine = TargetPlatform::from_triple("powerpc64-unix-linux").unwrap();
        let big = "powerpc64-linux-gnu";
        let little = "powerpc64le-linux-gnu";
        let (native, other) = if cfg!(target_endian = "big") {
            (big, little)
        } else {
            (little, big)
        };
        let target = report(compiler(CompilerKind::Gcc, "target-g++", None), None);
        let host = report(
            compiler(CompilerKind::Gcc, "g++", None),
            Some(compiler(CompilerKind::Clang, "clang", Some(other))),
        );
        let runner = FakeRunner::new().with("g++", &["-dumpmachine"], native, "", 0);
        assert_matches!(
            check_build_machine_compilers(&host, &target, &machine, &runner),
            Err(BuildMachineToolchainError::Mismatch { compiler, actual, .. })
                if compiler == "clang" && actual == other
        );
        let result = check_compiler_targets(&host, &machine, false, &runner).unwrap();
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains(other));

        let matching = report(compiler(CompilerKind::Clang, "clang++", Some(native)), None);
        check_build_machine_compilers(&matching, &target, &machine, &runner).unwrap();
    }

    #[test]
    fn arm_host_byte_order_depends_on_the_compiler_spelling() {
        for (os, gcc_big) in [("linux", true), ("freebsd", true), ("netbsd", false)] {
            let host = TargetPlatform::from_triple(&format!("arm-unix-{os}")).unwrap();
            let bare = TargetPlatform::from_triple(&format!("armv7b-unknown-{os}")).unwrap();
            let eb = TargetPlatform::from_triple(&format!("armv7eb-unknown-{os}")).unwrap();
            assert!(host_target_matches(
                &bare,
                &host,
                CompilerKind::Gcc,
                gcc_big
            ));
            assert!(host_target_matches(
                &bare,
                &host,
                CompilerKind::Clang,
                false
            ));
            assert!(host_target_matches(&eb, &host, CompilerKind::Clang, true));
        }
    }

    #[test]
    fn native_build_warns_about_a_compiler_for_another_machine() {
        let report = report(
            compiler(
                CompilerKind::Clang,
                "/bin/clang++",
                Some("x86_64-pc-linux-gnu"),
            ),
            Some(compiler(
                CompilerKind::Clang,
                "/bin/clang",
                Some("aarch64-alpine-linux-musl"),
            )),
        );
        let targets =
            check_compiler_targets(&report, &linux_arm64(), false, &FakeRunner::new()).unwrap();
        assert_eq!(targets.clang_target, None);
        assert_eq!(targets.warnings.len(), 1, "{:?}", targets.warnings);
        assert!(targets.warnings[0].contains("x86_64-pc-linux-gnu"));
    }
}
