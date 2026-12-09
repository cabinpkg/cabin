//! The command line Ninja hands to `CreateProcess` on Windows, with a
//! Verus proof that the C runtime's argument rules (modeled in
//! `cabin_driver::argv_model`) split it back into the arguments it was
//! made from.  `VERIFICATION.md` states the theorem and what it leaves
//! out.

use vstd::prelude::*;

#[cfg(verus_only)]
use cabin_driver::argv_model::splits_to;
#[cfg(verus_only)]
use cabin_driver::dialect::{arg_texts, rsp_line};
use cabin_driver::join_args;

use crate::error::NinjaError;
use crate::trusted::unquotable_argument;

verus! {

pub open spec fn has_nul(s: Seq<char>) -> bool {
    exists|i: int| 0 <= i < s.len() && (#[trigger] s[i]) == '\0'
}

/// Whether `arg` holds a NUL.
fn contains_nul(arg: &str) -> (nul: bool)
    ensures
        nul == has_nul(arg@),
{
    for c in iter: arg.chars()
        invariant
            iter.seq() == arg@,
            forall|i: int| 0 <= i < iter.index() ==> arg@[i] != '\0',
    {
        if c == '\0' {
            assert(arg@[iter.index() as int] == '\0');
            return true;
        }
    }
    false
}

/// Join an argv into a single Windows command line, following the
/// C runtime's rules for splitting a command line into arguments, which
/// is how a program started by `CreateProcess` reads it.  This is the
/// quoting Ninja needs on Windows, where it launches commands with no
/// shell.
///
/// Returns [`NinjaError::UnquotableArgument`] for an argument
/// containing a NUL byte (which cannot appear in a Windows command
/// line), matching `shell_join`'s contract.
///
/// Verus proves it returns `Err` exactly when an argument holds a NUL,
/// and otherwise `join_args`'s line: `windows_quote_arg`'s spelling of
/// each argument, one space between them.  That line splits back into
/// the arguments, in order, under the model's rules for arguments
/// (`splits_to`).  The program name, the first token, is read by other
/// rules; the statement applies the argument rules to it as well.
pub fn windows_join(args: &[String]) -> (r: Result<String, NinjaError>)
    ensures
        match r {
            Ok(out) => {
                &&& forall|i: int| 0 <= i < args@.len() ==> !has_nul(#[trigger] args@[i]@)
                &&& out@ == rsp_line(true, arg_texts(args@))
                &&& splits_to(out@, arg_texts(args@))
            },
            Err(_) => exists|i: int| 0 <= i < args@.len() && has_nul((#[trigger] args@[i])@),
        },
{
    let mut i = 0;
    while i < args.len()
        invariant
            i <= args.len(),
            forall|j: int| 0 <= j < i ==> !has_nul(#[trigger] args@[j]@),
        decreases args.len() - i,
    {
        if contains_nul(&args[i]) {
            return Err(unquotable_argument(&args[i]));
        }
        i += 1;
    }
    Ok(join_args(true, args))
}

} // verus!
