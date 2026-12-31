//! What a build does about a flag that forces a header.
//!
//! A source with a precompiled header of Cabin's reads that one first.
//! The compile that makes it can read what a flag forces ahead of it, and
//! the source then reads that again.  Either can change what a header
//! means, and a compiler need not report it.  So a build refuses the flag:
//! the planner among the raw flags of a compile, and
//! [`validate_forced_includes`] in a file that they name.

#[cfg(verus_only)]
use cabin_driver::lower::words;
use cabin_driver::{BuildAction, CompileAction, CompileMode, PchFormat};
use vstd::prelude::verus;
#[cfg(verus_only)]
use vstd::{prelude::*, utf8::encode_utf8};

#[cfg(verus_only)]
use crate::saved_temps::has_raw_flag;
use crate::saved_temps::starts_with;
use crate::{BuildError, BuildGraph};

verus! {

/// Whether `bytes` are an option that forces a header, a precompiled one
/// included, with or without its name.  `--include-directory` and its kin
/// name include paths, so this leaves out a joined name that starts with
/// `-`.  GCC also takes `--imacros` cut short, but its source then refuses
/// the precompiled header, and the build stops.
pub open spec fn option_forces(bytes: Seq<u8>) -> bool {
    ||| b"-include"@.is_prefix_of(bytes)
    ||| b"-imacros"@.is_prefix_of(bytes)
    ||| b"-chain-include"@.is_prefix_of(bytes)
    ||| b"--imacros"@.is_prefix_of(bytes)
    ||| b"--include"@.is_prefix_of(bytes) && (bytes.len() == 9 || bytes[9] != b'-')
}

/// Whether `flag` has GCC or Clang force a header, also through an option
/// that passes others on.
pub open spec fn flag_forces(flag: Seq<char>) -> bool {
    let bytes = encode_utf8(flag);
    ||| option_forces(bytes)
    ||| b"-Xclang="@.is_prefix_of(bytes) && option_forces(bytes.skip(8))
    ||| b"-Wp,"@.is_prefix_of(bytes) && exists|comma: int|
        0 <= comma < bytes.len() && bytes[comma] == b',' && option_forces(#[trigger] bytes.skip(comma + 1))
}

fn forces(bytes: &[u8]) -> (does: bool)
    ensures does == option_forces(bytes@),
{
    starts_with(bytes, b"-include") || starts_with(bytes, b"-imacros")
        || starts_with(bytes, b"-chain-include") || starts_with(bytes, b"--imacros")
        || starts_with(bytes, b"--include") && (bytes.len() == 9 || bytes[9] != b'-')
}

fn rest_forces(bytes: &[u8], start: usize) -> (does: bool)
    requires start <= bytes@.len(),
    ensures does == option_forces(bytes@.skip(start as int)),
{
    let rest = vstd::slice::slice_subrange(bytes, start, bytes.len());
    assert(rest@ =~= bytes@.skip(start as int));
    forces(rest)
}

pub(crate) fn forces_include(flag: &str) -> (does: bool)
    ensures does == flag_forces(flag@),
{
    let bytes = flag.as_bytes();
    if forces(bytes) || starts_with(bytes, b"-Xclang=") && rest_forces(bytes, 8) {
        return true;
    }
    if !starts_with(bytes, b"-Wp,") {
        return false;
    }
    for comma in 0..bytes.len()
        invariant
            bytes@ == encode_utf8(flag@),
            b"-Wp,"@.is_prefix_of(bytes@),
            forall|i: int| 0 <= i < comma && bytes@[i] == b',' ==> !option_forces(#[trigger] bytes@.skip(i + 1)),
    {
        if bytes[comma] == b',' && rest_forces(bytes, comma + 1) {
            return true;
        }
    }
    false
}

/// Whether `flag` has a compile of `c` that precompiles a header with GCC
/// or Clang force another one.
pub open spec fn flag_joins_precompile(flag: Seq<char>, c: CompileAction) -> bool {
    c.mode matches CompileMode::Precompile(pch) && !(pch.format is Msvc) && flag_forces(flag)
}

pub(crate) fn joins_precompile(flag: &str, c: &CompileAction) -> (does: bool)
    ensures does == flag_joins_precompile(flag@, *c),
{
    match &c.mode {
        CompileMode::Precompile(pch) => !matches!(pch.format, PchFormat::Msvc) && forces_include(flag),
        _ => false,
    }
}

/// One of `flags` that [`flag_joins_precompile`], if any does.
fn joining_flag<'a>(flags: &'a [String], c: &CompileAction) -> (found: Option<&'a String>)
    ensures
        match found {
            Some(flag) => words(flags@).contains(flag@) && flag_joins_precompile(flag@, *c),
            None => forall|word: Seq<char>| #[trigger] words(flags@).contains(word)
                ==> !flag_joins_precompile(word, *c),
        },
{
    for flag in seen: flags
        invariant forall|i: int| 0 <= i < seen.index() ==> !flag_joins_precompile(#[trigger] flags@[i]@, *c),
    {
        if joins_precompile(flag, c) {
            assert(words(flags@)[seen.index() as int] == flag@);
            return Some(flag);
        }
    }
    None
}

/// Whether `action` precompiles a header beside one that a flag forces.
pub open spec fn precompiles_beside(action: BuildAction) -> bool {
    action matches BuildAction::Compile(c) && exists|flag: Seq<char>| #[trigger]
        has_raw_flag(c, flag) && flag_joins_precompile(flag, c)
}

/// Refuse a graph, after [`BuildGraph::expand_response_files`], that
/// precompiles a header beside one that a flag forces.
///
/// # Errors
/// [`BuildError::PchBesideInclude`] for the first such header, with a flag
/// that is the reason.
pub fn validate_forced_includes(graph: &BuildGraph) -> (result: Result<(), BuildError>)
    ensures
        match result {
            Ok(()) => forall|i: int| 0 <= i < graph.actions@.len()
                ==> !precompiles_beside(#[trigger] graph.actions@[i]),
            Err(error) => {
                &&& error matches BuildError::PchBesideInclude { header, flag }
                &&& exists|i: int| 0 <= i < graph.actions@.len()
                    && (#[trigger] graph.actions@[i] matches BuildAction::Compile(c)
                        && (c.mode matches CompileMode::Precompile(pch) && pch.header == header)
                        && has_raw_flag(c, flag@) && flag_joins_precompile(flag@, c))
                    && forall|j: int| 0 <= j < i ==> !precompiles_beside(#[trigger] graph.actions@[j])
            },
        },
{
    for action in seen: &graph.actions
        invariant forall|i: int| 0 <= i < seen.index() ==> !precompiles_beside(#[trigger] graph.actions@[i]),
    {
        let BuildAction::Compile(c) = action else { continue };
        let CompileMode::Precompile(pch) = &c.mode else { continue };
        let flag = match joining_flag(&c.arguments.provider_flags, c) {
            None => joining_flag(&c.arguments.extra_flags, c),
            flag => flag,
        };
        if let Some(flag) = flag {
            return Err(BuildError::PchBesideInclude { header: pch.header.clone(), flag: flag.clone() });
        }
    }
    Ok(())
}

} // verus!
