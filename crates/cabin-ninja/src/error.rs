use std::path::PathBuf;

use thiserror::Error;
use vstd::prelude::*;

/// Errors produced while serializing a [`cabin_build::BuildGraph`] as Ninja
/// or as `compile_commands.json`.
#[derive(Debug, Error)]
pub enum NinjaError {
    #[error("failed to write {path}", path = path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to serialize compile_commands.json")]
    Json(#[from] serde_json::Error),

    /// A path token carried a literal `\n`, `\r`, or NUL.  Ninja has
    /// no escape for any of them in token positions: a newline ends the
    /// build statement, a carriage return that does not precede one is
    /// a "lexing error", and a NUL is read as the end of the file.
    #[error(
        "path {} contains a newline, carriage return, or NUL; cannot be encoded in Ninja syntax",
        .0.display()
    )]
    PathHasNewline(PathBuf),

    /// An empty path can disappear from a `build` or `default`
    /// statement without a parse error.
    #[error("an empty path cannot be encoded in Ninja syntax")]
    EmptyPath,

    /// A dyndep file has no variable to spell a `|` with, as
    /// `build.ninja` has.
    #[error(
        "path {} contains `|`, which Ninja cannot read in the file that orders the compiles of C++ modules; build them in a directory, and from sources, named without one",
        .0.display()
    )]
    DyndepPathHasPipe(PathBuf),

    /// A Ninja variable value (e.g. `command` or `description`)
    /// carried a literal `\n`, `\r`, or NUL.  A newline would end the
    /// assignment and let what follows be read as a fresh Ninja
    /// statement; a carriage return that does not precede one, or a
    /// NUL, makes Ninja reject the file.  We refuse all three before
    /// the file is written.  Carries the offending value verbatim so
    /// the diagnostic points at the manifest-derived input.
    #[error("Ninja variable value contains a newline, carriage return, or NUL: {0:?}")]
    ValueHasNewline(String),

    /// A command argument could not be safely encoded as a POSIX
    /// shell token (for example, it contained a NUL byte).  The
    /// generated `build.ninja` would otherwise be ambiguous when
    /// re-parsed by `sh`, so we refuse the whole render.  Carries the
    /// offending argument verbatim.
    #[error("command argument cannot be shell-quoted: {0:?}")]
    UnquotableArgument(String),

    /// `clang-cl` hands a long link to the linker in a file in which a
    /// character of this argument changes what follows it
    /// ([`cabin_driver::garbled_by_clang_cl`]).
    #[error(
        "a link is too long for clang-cl to give the linker {0:?}, which has a character with the byte 0A in UTF-16, such as U+4E0A or U+200A; compile and link with cl, or rename the file or directory"
    )]
    UnlinkableByClangCl(String),

    /// A compile the graph's dialect has no command line for;
    /// [`cabin_driver::Unlowerable`] says why.
    #[error("a compile has no command line: {0}")]
    Unlowerable(#[from] cabin_driver::Unlowerable),
}

verus! {

// Shows Verus the variants of `NinjaError`. The type itself is not opted in, because
// Verus cannot verify what thiserror generates for it.
#[cfg(verus_only)]
#[verifier::external_type_specification]
pub struct ExNinjaError(NinjaError);

} // verus!
