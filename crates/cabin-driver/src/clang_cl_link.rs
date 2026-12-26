//! What a long link by `clang-cl` on Windows cannot hand on to the linker.
//!
//! `clang-cl` runs the linker with a UTF-16 file when that command has 32,000
//! code units, and writes the file in text mode.  Windows then puts a byte 0D
//! in front of each byte 0A, so the linker reads all that follows one byte
//! off.

use vstd::prelude::*;

use crate::action::BuildAction;
use crate::dialect::{Dialect, join_args};
use crate::lower::{Unlowerable, lower};

verus! {

/// Whether a byte of a UTF-16 code unit is 0A.
spec fn has_line_feed(unit: u16) -> bool {
    unit % 0x100 == 0x0A || unit / 0x100 == 0x0A
}

spec fn garbled(argument: Seq<u16>) -> bool {
    exists|i: int| 0 <= i < argument.len() && has_line_feed(#[trigger] argument[i])
}

/// Whether `action` is a link by `clang-cl` on Windows.
fn is_clang_cl_link(action: &BuildAction, windows_host: bool) -> (is: bool)
    ensures
        is == (windows_host && (action matches BuildAction::Link(link) && link.clang_cl)),
{
    match action {
        BuildAction::Link(link) => windows_host && link.clang_cl,
        _ => false,
    }
}

/// The first of `arguments` that the linker could read wrongly, all in UTF-16
/// and `length` code units long as a command line.
fn first_garbled(arguments: &[Vec<u16>], length: usize, limit: usize) -> (found: Option<usize>)
    ensures
        match found {
            Some(at) => length > limit && at < arguments@.len() && garbled(arguments@[at as int]@)
                && forall|i: int| 0 <= i < at ==> !garbled(#[trigger] arguments@[i]@),
            None => length > limit ==> forall|i: int|
                0 <= i < arguments@.len() ==> !garbled(#[trigger] arguments@[i]@),
        },
{
    if length <= limit {
        return None;
    }
    let mut at = 0;
    while at < arguments.len()
        invariant
            length > limit,
            forall|i: int| 0 <= i < at ==> !garbled(#[trigger] arguments@[i]@),
        decreases arguments.len() - at,
    {
        if arguments[at].iter().any(|unit: &u16| -> (found: bool)
            ensures found == has_line_feed(*unit),
            { *unit % 0x100 == 0x0A || *unit / 0x100 == 0x0A })
        {
            return Some(at);
        }
        at += 1;
    }
    None
}

} // verus!

/// The argument for which `action` must not run, if there is one: a link by
/// `clang-cl` on Windows whose command has more than `limit` UTF-16 code
/// units, and that the linker could read wrongly.
///
/// The caller keeps `limit` so far below 32,000 that the quotes and options
/// that `clang-cl` adds fit in between.  What it takes from a response file or
/// an environment variable is not counted, nor are its quotes around thousands
/// of very short arguments.  Only the user's own flags can have either.
///
/// Outside Verus: `str::encode_utf16` has no specification.  Assumed is that
/// it gives the code units of the text.
/// `a_long_clang_cl_link_has_no_byte_that_windows_adds_to` covers it.
///
/// # Errors
/// Those of [`lower()`].
pub fn garbled_by_clang_cl(
    dialect: Dialect,
    action: &BuildAction,
    windows_host: bool,
    limit: usize,
) -> Result<Option<String>, Unlowerable> {
    if !is_clang_cl_link(action, windows_host) {
        return Ok(None);
    }
    let mut command = lower(dialect, action)?.command;
    let length = join_args(true, &command).encode_utf16().count();
    let arguments: Vec<Vec<u16>> = command
        .iter()
        .map(|argument| argument.encode_utf16().collect())
        .collect();
    Ok(first_garbled(&arguments, length, limit).map(|at| command.swap_remove(at)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{LinkAction, LinkOutput};

    #[test]
    fn a_long_clang_cl_link_has_no_byte_that_windows_adds_to() {
        let link = |object: &str, clang_cl| {
            BuildAction::Link(LinkAction {
                linker: "clang-cl.exe".into(),
                clang_cl,
                target: None,
                sysroot: None,
                output: "C:/b/app.exe".into(),
                produces: LinkOutput::Executable,
                rpath: Vec::new(),
                rpath_link: Vec::new(),
                inputs: vec!["C:/b/main.obj".into(), object.into()],
                arguments: vec!["/LIBPATH:C:/\u{a0a}".to_owned()],
                link_libs: Vec::new(),
                frameworks: Vec::new(),
                weak_frameworks: Vec::new(),
                rerun_stamp: None,
                flag_files: Vec::new(),
                description: String::new(),
            })
        };
        let garbled = |action: &BuildAction, windows_host, limit| {
            garbled_by_clang_cl(Dialect::Msvc, action, windows_host, limit).unwrap()
        };
        // The byte 0A is the low or the high one of the only code unit, or
        // the low one of a surrogate.
        for character in ['\u{200a}', '\u{4e0a}', '\u{0a05}', '\u{1f60a}', '\u{12800}'] {
            let object = format!("C:/b/\u{3042}{character}b.obj");
            let long = link(&object, true);
            let command = lower(Dialect::Msvc, &long).unwrap().command;
            let length = join_args(true, &command).encode_utf16().count();
            assert_eq!(garbled(&long, true, length), None);
            assert_eq!(garbled(&long, true, length - 1), Some(object.clone()));
            assert_eq!(garbled(&long, false, 0), None);
            assert_eq!(garbled(&link(&object, false), true, 0), None);
        }
        // The argument after the objects has one too.
        let object = "C:/b/J \u{e9}\u{3000}\u{3042}\u{4e00}\u{1f600}.obj";
        let found = garbled(&link(object, true), true, 0);
        assert_eq!(found.as_deref(), Some("/LIBPATH:C:/\u{a0a}"));
    }
}
