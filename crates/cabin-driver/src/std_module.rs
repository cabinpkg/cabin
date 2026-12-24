//! Compile and link settings for a toolchain's installed `std` module.

use crate::{CompileAction, CompileArguments, CompileMode, Dialect, ModuleFormat, path_str};
#[cfg(verus_only)]
use crate::{
    lower::{grouped, texts, words},
    path_text,
};
use cabin_core::Checksum;
use camino::Utf8PathBuf;
use vstd::prelude::*;

/// The modules discovered for one compiler invocation. Only the digest,
/// never a vendor-supplied path, names a directory in the build tree.
#[derive(Debug, Clone)]
#[verus_verify]
pub struct StdModule {
    pub identity: Checksum,
    pub source: Utf8PathBuf,
    /// The source of `std.compat`, which exports `std` and the global names
    /// of the C library.
    pub compat_source: Utf8PathBuf,
    pub system_include_dirs: Vec<Utf8PathBuf>,
}

verus! {

/// C++ reserves names with a leading underscore in the global namespace,
/// so only such a macro can configure the library (`_LIBCPP_...`).
pub open spec fn reserved(define: Seq<char>) -> bool {
    define.len() > 0 && define[0] == '_'
}

/// A raw flag that only matters to the source it compiles: a warning
/// option, or a macro that cannot configure the library. `-Wl,` and
/// the like pass options to another tool. All options of `cl.exe` that
/// start with `W` or `w` are about warnings, and it takes `/` for `-`.
/// For GCC and Clang, a word with a leading `/` is a path.
pub open spec fn private(dialect: Dialect, flag: Seq<char>) -> bool {
    let bytes = vstd::utf8::encode_utf8(flag);
    ||| dialect is Msvc && bytes.len() > 1 && (bytes[0] == b'-' || bytes[0] == b'/')
        && (bytes[1] == b'W' || bytes[1] == b'w'
            || bytes.len() > 2 && bytes[1] == b'D' && bytes[2] != b'_')
    ||| bytes.len() > 1 && bytes[0] == b'-' && bytes[1] == b'W'
        && !(bytes.len() > 3 && bytes[3] == b',')
    ||| bytes.len() > 2 && bytes[0] == b'-' && bytes[1] == b'D' && bytes[2] != b'_'
    ||| flag == "-w"@ || flag == "-pedantic"@ || flag == "-pedantic-errors"@
}

fn is_private(dialect: Dialect, flag: &str) -> (answer: bool)
    ensures
        answer == private(dialect, flag@),
{
    let bytes = flag.as_bytes();
    matches!(dialect, Dialect::Msvc) && bytes.len() > 1 && (bytes[0] == b'-' || bytes[0] == b'/')
        && (bytes[1] == b'W' || bytes[1] == b'w'
            || bytes.len() > 2 && bytes[1] == b'D' && bytes[2] != b'_')
        || bytes.len() > 1 && bytes[0] == b'-' && bytes[1] == b'W'
            && !(bytes.len() > 3 && bytes[3] == b',')
        || bytes.len() > 2 && bytes[0] == b'-' && bytes[1] == b'D' && bytes[2] != b'_'
        || flag == "-w" || flag == "-pedantic" || flag == "-pedantic-errors"
}

/// `-Xclang` and the like take the next word, whatever it looks like.
pub open spec fn takes_next(flag: Seq<char>) -> bool {
    let bytes = vstd::utf8::encode_utf8(flag);
    bytes.len() > 1 && bytes[0] == b'-' && bytes[1] == b'X'
}

fn has_operand(flag: &str) -> (answer: bool)
    ensures
        answer == takes_next(flag@),
{
    let bytes = flag.as_bytes();
    bytes.len() > 1 && bytes[0] == b'-' && bytes[1] == b'X'
}

pub open spec fn shared_flags(dialect: Dialect, flags: Seq<Seq<char>>) -> Seq<Seq<char>>
    decreases flags.len(),
{
    if flags.len() == 0 {
        seq![]
    } else {
        let before = shared_flags(dialect, flags.drop_last());
        if private(dialect, flags.last()) && !(flags.len() > 1 && takes_next(flags[flags.len() - 2])) {
            before
        } else {
            before.push(flags.last())
        }
    }
}

fn keep_shared(dialect: Dialect, flags: Vec<String>) -> (kept: Vec<String>)
    ensures
        words(kept@) == shared_flags(dialect, words(flags@)),
{
    let ghost all = flags@;
    let mut kept: Vec<String> = Vec::new();
    let mut operand = false;
    for flag in iter: flags
        invariant
            iter.seq() == all,
            operand == (iter.index() > 0 && takes_next(all[iter.index() - 1]@)),
            words(kept@) == shared_flags(dialect, words(all.take(iter.index()))),
    {
        proof {
            let seen = words(all.take(iter.index() + 1));
            assert(seen.drop_last() =~= words(all.take(iter.index())));
            assert(seen.last() == flag@);
        }
        let next = has_operand(flag.as_str());
        if operand || !is_private(dialect, flag.as_str()) {
            let ghost before = kept@;
            kept.push(flag);
            assert(words(kept@) =~= words(before).push(flag@));
        }
        operand = next;
    }
    assert(all.take(all.len() as int) =~= all);
    kept
}

/// The settings that importers of one standard module must agree on.
/// Compilers load a module into a compile with other include directories,
/// macros, warnings or position independence, or with more CPU features.
/// Code from the module follows its importer's settings for floating-point
/// code, aliasing and Objective-C.  Drop them here so that a target's
/// private settings never split the module.
/// `pic` builds an object that programs and shared libraries can link.
pub fn settings(dialect: Dialect, importer: CompileAction, pic: bool) -> (shared: CompileAction)
    ensures
        shared == (CompileAction {
            arguments: CompileArguments {
                include_dirs: shared.arguments.include_dirs,
                system_include_dirs: shared.arguments.system_include_dirs,
                instruction_sets: shared.arguments.instruction_sets,
                defines: shared.arguments.defines,
                provider_flags: shared.arguments.provider_flags,
                extra_flags: shared.arguments.extra_flags,
                pic,
                fp_contract: None,
                float_store: false,
                strict_aliasing: true,
                objc_arc: false,
                ..importer.arguments
            },
            ..importer
        }),
        shared.arguments.include_dirs@.len() == 0,
        shared.arguments.system_include_dirs@.len() == 0,
        shared.arguments.instruction_sets@.len() == 0,
        words(shared.arguments.defines@)
            == words(importer.arguments.defines@).filter(|d: Seq<char>| reserved(d)),
        words(shared.arguments.provider_flags@)
            == shared_flags(dialect, words(importer.arguments.provider_flags@)),
        words(shared.arguments.extra_flags@)
            == shared_flags(dialect, words(importer.arguments.extra_flags@)),
{
    let ghost all = importer.arguments.defines@;
    let ghost keep = |d: Seq<char>| reserved(d);
    let mut defines: Vec<String> = Vec::new();
    for define in iter: importer.arguments.defines
        invariant
            iter.seq() == all,
            keep == (|d: Seq<char>| reserved(d)),
            words(defines@) == words(all.take(iter.index())).filter(keep),
    {
        proof {
            let before = words(all.take(iter.index()));
            assert(words(all.take(iter.index() + 1)) =~= before.push(define@));
            before.lemma_filter_push(define@, keep);
        }
        let mut chars = define.as_str().chars();
        if chars.next() == Some('_') {
            let ghost kept = defines@;
            defines.push(define);
            assert(words(defines@) =~= words(kept).push(define@));
        }
    }
    assert(all.take(all.len() as int) =~= all);
    CompileAction {
        arguments: CompileArguments {
            include_dirs: Vec::new(),
            system_include_dirs: Vec::new(),
            instruction_sets: Vec::new(),
            defines,
            provider_flags: keep_shared(dialect, importer.arguments.provider_flags),
            extra_flags: keep_shared(dialect, importer.arguments.extra_flags),
            pic,
            fp_contract: None,
            float_store: false,
            strict_aliasing: true,
            objc_arc: false,
            ..importer.arguments
        },
        ..importer
    }
}

/// Append the same vendor options to the probe and the actual compile.
/// The user cannot fix a warning in the vendor's source, so `-Werror`
/// must not turn one into a failure. `cl.exe` reads `-w` as `/w`.
pub fn provider_flags(flags: &mut Vec<String>, directories: &[Utf8PathBuf])
    ensures
        words(final(flags)@) == words(old(flags)@)
            + grouped(seq!["-isystem"@], texts(directories@)) + seq!["-w"@],
{
    crate::lower::gnu_system_includes(flags, directories);
    flags.push("-w".to_owned());
}

/// Compile one of the modules with its importers' [`settings`]. The
/// metadata's include paths follow all user flags, as in the probe.
pub fn compile(
    source: Utf8PathBuf, system_include_dirs: &[Utf8PathBuf], consumer: CompileAction,
    object: Utf8PathBuf, depfile: Utf8PathBuf,
) -> (provider: CompileAction)
    ensures
        provider.description@ == "CXX "@ + path_text(object),
        provider == (CompileAction {
            source,
            object,
            depfile: Some(depfile),
            mode: CompileMode::Object,
            compiler_wrapper: None,
            modules: None,
            pch: None,
            description: provider.description,
            arguments: CompileArguments {
                extra_flags: provider.arguments.extra_flags,
                ..consumer.arguments
            },
            ..consumer
        }),
        words(provider.arguments.extra_flags@) == words(consumer.arguments.extra_flags@)
            + grouped(seq!["-isystem"@], texts(system_include_dirs@)) + seq!["-w"@],
{
    let mut arguments = consumer.arguments;
    provider_flags(&mut arguments.extra_flags, system_include_dirs);
    let mut description = "CXX ".to_owned();
    description.push_str(path_str(&object));
    CompileAction {
        source,
        object,
        depfile: Some(depfile),
        mode: CompileMode::Object,
        compiler_wrapper: None,
        modules: None,
        pch: None,
        arguments,
        description,
        ..consumer
    }
}

pub open spec fn conflict(format: ModuleFormat, args: Seq<String>) -> bool {
    match format {
        ModuleFormat::Clang => exists|i: int| 0 <= i < args.len()
            && ((#[trigger] args[i])@ == "-stdlib=libstdc++"@ || args[i]@ == "--stdlib=libstdc++"@
                || args[i]@ == "-stdlib=platform"@ || args[i]@ == "--stdlib=platform"@),
        ModuleFormat::Gcc => exists|i: int| 0 <= i < args.len()
            && ((#[trigger] args[i])@ == "-stdlib=libc++"@ || args[i]@ == "--stdlib=libc++"@),
        _ => false,
    }
}

pub open spec fn runtime_words(format: ModuleFormat, args: Seq<String>) -> Seq<Seq<char>> {
    let selected = exists|i: int| 0 <= i < args.len()
        && ((#[trigger] args[i])@ == "-stdlib=libc++"@ || args[i]@ == "--stdlib=libc++"@);
    if format is Clang && !conflict(format, args) && !selected {
        words(args).push("-stdlib=libc++"@)
    } else { words(args) }
}

/// A link taking a libc++ provider also needs its runtime. Clang can
/// default to libstdc++ at link time even when the C++ compile selected
/// libc++. An explicit `platform` can reset the link to libstdc++.
/// GCC links libstdc++ by itself, and only some builds of it have the option.
/// The objects of `cl.exe` name their own libraries.
///
/// # Errors
/// Returns an error for an incompatible or ambiguous library selection.
pub fn link_library(format: ModuleFormat, arguments: &mut Vec<String>) -> (result: Result<(), &'static str>)
    ensures
        result is Err <==> conflict(format, old(arguments)@),
        words(final(arguments)@) =~= runtime_words(format, old(arguments)@),
{
    if matches!(format, ModuleFormat::Gcc) && arguments.iter().any(|arg: &String| -> (other: bool)
        ensures other == (arg@ == "-stdlib=libc++"@ || arg@ == "--stdlib=libc++"@),
    {
        arg.as_str() == "-stdlib=libc++" || arg.as_str() == "--stdlib=libc++"
    }) {
        return Err("`import-std` with libstdc++ cannot use `-stdlib=libc++` at link time. Check the link flags");
    }
    if !matches!(format, ModuleFormat::Clang) {
        return Ok(());
    }
    if arguments.iter().any(|arg: &String| -> (other: bool)
        ensures other == (arg@ == "-stdlib=libstdc++"@ || arg@ == "--stdlib=libstdc++"@
            || arg@ == "-stdlib=platform"@ || arg@ == "--stdlib=platform"@),
    {
        arg.as_str() == "-stdlib=libstdc++" || arg.as_str() == "--stdlib=libstdc++"
            || arg.as_str() == "-stdlib=platform" || arg.as_str() == "--stdlib=platform"
    }) {
        return Err("`import-std` with libc++ requires `-stdlib=libc++` at link time. Check the link flags");
    }
    if !arguments.iter().any(|arg: &String| -> (selected: bool)
        ensures selected == (arg@ == "-stdlib=libc++"@ || arg@ == "--stdlib=libc++"@),
    {
        arg.as_str() == "-stdlib=libc++" || arg.as_str() == "--stdlib=libc++"
    }) {
        arguments.push("-stdlib=libc++".to_owned());
    }
    Ok(())
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_module_keeps_only_the_flags_its_importers_must_share() {
        let kept_by = |dialect, flags: &[&str]| {
            keep_shared(dialect, flags.iter().map(|&f| f.to_owned()).collect())
        };
        let kept = |flags: &[&str]| kept_by(Dialect::GnuLike, flags);
        let private = [
            "-Wall",
            "-Wno-error=x",
            "-W",
            "-w",
            "-pedantic",
            "-DPLAIN",
            "-DA=_",
        ];
        assert!(kept(&private).is_empty());
        let shared = [
            "-pthread",
            "-D_LIBCPP_X=1",
            "-D",
            "PLAIN",
            "-Wp,-DX",
            "-Xclang",
            "-Wall",
            "-O2",
            "-include",
            "/workspace/config.h",
            "-isystem",
            "/Developer/include",
        ];
        assert_eq!(kept(&shared), shared);
        let private = ["/W4", "/WX", "/wd4996", "-wd4996", "/DPLAIN", "-DA=_"];
        assert!(kept_by(Dialect::Msvc, &private).is_empty());
        let shared = ["/D_ITERATOR_DEBUG_LEVEL=0", "/D", "PLAIN", "/GR-"];
        assert_eq!(kept_by(Dialect::Msvc, &shared), shared);
    }

    #[test]
    fn the_clang_link_also_selects_libcxx() {
        let mut flags = vec!["-flto".to_owned()];
        link_library(ModuleFormat::Clang, &mut flags).unwrap();
        link_library(ModuleFormat::Clang, &mut flags).unwrap();
        assert_eq!(flags, ["-flto", "-stdlib=libc++"]);
        for arg in ["-stdlib=libstdc++", "--stdlib=platform"] {
            let mut flags = vec![arg.to_owned()];
            assert!(link_library(ModuleFormat::Clang, &mut flags).is_err());
            assert_eq!(flags, [arg]);
        }
    }

    #[test]
    fn gcc_links_its_own_library_without_a_flag() {
        let mut flags = vec!["-flto".to_owned()];
        link_library(ModuleFormat::Gcc, &mut flags).unwrap();
        assert_eq!(flags, ["-flto"]);
        let mut flags = vec!["-stdlib=libc++".to_owned()];
        assert!(link_library(ModuleFormat::Gcc, &mut flags).is_err());
    }
}
