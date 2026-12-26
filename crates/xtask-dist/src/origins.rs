//! Statements in the sources of linked crates that code came from
//! somewhere else, compared with the ones somebody has already read
//! (`origins.lock`).
//!
//! A crate's metadata and license files need not mention code copied
//! into it, and only a reader can tell whether a statement calls for a
//! notice. So this finds the statements that a pull request adds, and
//! the reader decides. It cannot find copied code whose source says
//! nothing, says it in words that [`COPIED`] does not know, or follows
//! one of its common phrases with a bare name ("taken from zlib").
//!
//! Verus proves which files and lines count, and the comparison. It has
//! no specifications for `regex`, `ignore`, file names and contents,
//! which these decisions start from, so a test covers those.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use ignore::WalkBuilder;
use regex::Regex;
use serde_json::Value;
use vstd::prelude::*;

const REVIEWED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/origins.lock");

/// Top directories of a crate whose code no dependent crate links.
const UNLINKED: [&str; 7] = [
    "benches", "ci", "examples", "fuzz", "test", "testdata", "tests",
];

const SOURCES: [&str; 14] = [
    "asm", "c", "cc", "cpp", "cxx", "h", "hh", "hpp", "hxx", "inc", "inl", "pl", "rs", "s",
];

/// How the names of files with terms start, in lower case.
const TERMS: [&str; 6] = [
    "copying",
    "copyright",
    "licen",
    "notice",
    "patents",
    "third",
];

static COPYRIGHT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)copyright( by\b|text:|.{0,12}(\(c\)|\d{4}))|\(c\) ?\d{4}|©|(?-i:^\W*(Portions )?[Cc]opyright:?\s+\p{Lu})",
    )
    .expect("a valid pattern")
});

/// Words for copying, or the address of a source file in a common
/// language. The common words count only with an address, a code span or
/// a word such as "crate" after them, because most of their uses say
/// nothing about origins.
static COPIED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        \b(adapted|forked|ported|translated|vendored)\ +from\b
        | https?://[^/\s]+/[^\s()\[\]?]+
          \.(asm|c|cc|cpp|cxx|go|h|hh|hpp|hxx|inc|inl|java|js|m|pl|py|rb|rs|s|swift|ts)([^\w./-]|\.?(\s|$))
        | https?://\S+/(source|src)/\S+\.(c|cc|cpp|cxx|h|hh|hpp|hxx|m|rs|s)(\.auto)?\.html
        | \b(based\ +off|based\ +on|fork\ +of|port\ +of
            |(borrowed|copied|derived|extracted|lifted|taken)\ +from)\b
          .*(://|\]\(|`|\b(crate|library|project)\b)",
    )
    .expect("a valid pattern")
});

/// Fail on a statement in `packages` that is not in the reviewed list,
/// or with `accept` rewrite the list.
///
/// # Errors
///
/// A new statement, or a crate or the list that cannot be read.
pub(crate) fn check<'a>(packages: impl Iterator<Item = &'a Value>, accept: bool) -> Result<()> {
    let mut found = BTreeMap::new();
    for package in packages {
        let manifest = Path::new(package["manifest_path"].as_str().unwrap_or_default());
        let directory = manifest.parent().context("no crate directory")?;
        let name = package["name"].as_str().unwrap_or_default();
        for (statement, file) in statements(directory)? {
            found.insert(format!("{name}: {statement}"), file);
        }
    }
    let lines: Vec<_> = found.keys().cloned().collect();
    if accept {
        return std::fs::write(REVIEWED, lines.join("\n") + "\n").context(REVIEWED);
    }
    let reviewed = std::fs::read_to_string(REVIEWED).context(REVIEWED)?;
    let reviewed: Vec<_> = reviewed.lines().map(str::to_owned).collect();
    let new = missing(&lines, &reviewed);
    ensure!(
        new.is_empty(),
        "linked crates have new statements about where code came from:\n\n{}\n\n\
         Read each in the crate; the path is one file that has it. If the code is copied and its license asks for a notice that \
         THIRD-PARTY-NOTICES.txt lacks, add it to bundled-notices.txt. Then run \
         `cargo dist-notices --accept-origins` and commit the updated list.",
        new.iter()
            .map(|line| format!("{line}\n    {}", found[*line].display()))
            .collect::<Vec<_>>()
            .join("\n")
    );
    Ok(())
}

verus! {

/// What a file of a crate is to [`statements`].
enum Kind {
    /// Code or a README.
    Text,
    Terms,
    Other,
}

/// The kind of a file whose name looks like that of a source file, a
/// README or terms.
fn kind(source: bool, readme: bool, terms: bool) -> (kind: Kind)
    ensures
        kind is Other <==> !source && !readme && !terms,
        kind is Terms <==> terms && !source,
{
    if terms && !source {
        Kind::Terms
    } else if source || readme {
        Kind::Text
    } else {
        Kind::Other
    }
}

/// Whether a name that counts only at the top of a crate, where a
/// folder's entries have `depth` 1, counts here.
fn at_top(depth: usize, named: bool) -> (counts: bool)
    ensures
        counts == (depth == 1 && named),
{
    depth == 1 && named
}

/// Whether a file is a statement itself: terms, except those with a
/// `known` name where [`crate::notices`] looks.
fn unread(terms: bool, depth: usize, known: bool) -> (unread: bool)
    ensures
        unread == (terms && !(depth == 1 && known)),
{
    terms && !at_top(depth, known)
}

/// How many lines, from one that matches [`COPIED`] or [`COPYRIGHT`] on,
/// a statement can take; the caller leaves out a second one without an
/// address. In terms, only copyright lines are statements.
fn length(terms: bool, copied: bool, copyright: bool) -> (lines: usize)
    ensures
        lines <= 2,
        lines == 0 <==> !copyright && (terms || !copied),
        lines == 2 <==> copied && !terms,
{
    match (copied && !terms, copyright) {
        (true, _) => 2,
        (false, true) => 1,
        (false, false) => 0,
    }
}

/// Whether the `found` statements of a file count. The one holder that
/// terms name is the crate's own.
fn count(terms: bool, found: usize) -> (count: bool)
    ensures
        count == (terms ==> found > 1),
{
    !terms || found > 1
}

/// The items of `found` that `listed` lacks.
pub(crate) fn missing<'a>(found: &'a [String], listed: &[String]) -> (missing: Vec<&'a String>)
    ensures
        forall|i: int| #![auto] 0 <= i < found.len() ==>
            listed.contains(&found[i]) || missing@.contains(&found[i]),
        forall|i: int| #![auto] 0 <= i < missing.len() ==>
            found@.contains(*missing[i]) && !listed.contains(missing[i]),
{
    let mut missing: Vec<&'a String> = Vec::new();
    for item in iter: found
        invariant
            forall|i: int| #![auto] 0 <= i < iter.index() ==>
                listed.contains(&found[i]) || missing@.contains(&found[i]),
            forall|i: int| #![auto] 0 <= i < missing.len() ==>
                found@.contains(*missing[i]) && !listed.contains(missing[i]),
    {
        if !listed.contains(item) {
            proof {
                let after = missing@.push(item);
                assert(after[missing.len() as int] == item);
                assert forall|x: &String| missing@.contains(x) implies #[trigger] after.contains(x) by {
                    let i = choose|i: int| 0 <= i < missing.len() && missing@[i] == x;
                    assert(after[i] == x);
                }
            }
            missing.push(item);
        }
    }
    missing
}

}

/// The statements in the sources and READMEs of the crate in
/// `directory`; the copyright lines of a file with terms that has
/// several; and the files with terms where [`crate::notices`] does not
/// look. Each with its file.
fn statements(directory: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut statements = BTreeMap::new();
    let walk = WalkBuilder::new(directory)
        .standard_filters(false)
        .sort_by_file_name(Ord::cmp)
        .filter_entry(|entry| {
            let unlinked = UNLINKED.iter().any(|name| entry.file_name() == *name);
            !at_top(entry.depth(), unlinked)
        })
        .build();
    for entry in walk {
        let entry = entry?;
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let starts = |starts: &[&str]| starts.iter().any(|start| name.starts_with(start));
        let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
        let source = SOURCES.contains(&extension);
        let terms = match kind(source, starts(&["readme"]), starts(&TERMS)) {
            Kind::Text => false,
            Kind::Terms => true,
            Kind::Other => continue,
        };
        let known = starts(&["licen", "notice"]) && !name.contains("third");
        if unread(terms, entry.depth(), known) {
            let file = path.strip_prefix(directory)?.to_string_lossy();
            statements.insert(format!("file {}", file.replace('\\', "/")), path.to_owned());
        }
        let bytes = std::fs::read(path).with_context(|| path.display().to_string())?;
        let text = String::from_utf8_lossy(&bytes);
        let mut found = BTreeMap::new();
        let mut lines = text.lines().peekable();
        while let Some(line) = lines.next() {
            // A comment can wrap before the address of the origin.
            let address = lines.peek().filter(|next| next.contains("://"));
            let copied = COPIED.is_match(line)
                || address.is_some() && COPIED.is_match(&format!("{line} ://"));
            let text = match length(terms, copied, COPYRIGHT.is_match(line)) {
                0 => continue,
                1 => [line, ""],
                _ => [line, address.copied().unwrap_or_default()],
            };
            let text: Vec<_> = text
                .iter()
                .map(|line| line.trim_start_matches([' ', '\t', '/', '*', '#', '!', '-', ';', '@']))
                .map(|line| line.trim_end_matches([' ', '\t', '/', '*']))
                .flat_map(str::split_whitespace)
                .collect();
            found.insert(text.join(" "), path.to_owned());
        }
        if count(terms, found.len()) {
            statements.extend(found);
        }
    }
    Ok(statements)
}

#[cfg(test)]
mod tests {
    use assert_fs::prelude::*;

    use super::*;

    #[test]
    fn a_crate_yields_what_it_says_about_code_from_elsewhere() {
        let root = assert_fs::TempDir::new().unwrap();
        let write = |path: &str, text: &str| root.child(path).write_str(text).unwrap();
        write(
            "src/lib.rs",
            r"
            //! Ported from the C library `lib`.

            /// Based on [other](https://example.org/other).

            // https://github.com/other/project/blob/main/src/table.c#L5

            // Definitions from https://example.org/source/a/b.h.auto.html

            // See https://github.com/me/other/blob/main/a.c. It is GPL.

            // See https://example.org/spec. The implementation is ported  from
            // <https://example.org/code>.
            /* Copyright (c) 2020  Somebody */
            /*
               Copyright 2021 by Another
            */
            // Adapted from musl.
            // Based on code that is Copyright (c) 2022 One More.
            // This is a line-by-line port of Somebody's
            // implementation in C++, <https://example.org>.
            // The result is derived from both arguments.
            ",
        );
        write(
            "src/ci/code.s",
            "@ Copyright Someone Else\nmov r0, r1 @ Ported from C#",
        );
        write("README.md", "A fork of `other`.");
        write("LICENSE-MIT", "Copyright (c) 2019 Me");
        write("LICENSE-ZLIB", "Copyright 2018 Me\nCopyright 2017 Other\n");
        write("LICENSE-THIRD-PARTY", "Copyright 2015 Other");
        write("src/copied/LICENSE", "Copyright 2016 Other");
        write("tests/lib.rs", "// Ported from the C library `test`.");
        let found = statements(root.path()).unwrap();
        assert_eq!(
            found.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "A fork of `other`.",
                "Adapted from musl.",
                "Based on [other](https://example.org/other).",
                "Based on code that is Copyright (c) 2022 One More.",
                "Copyright (c) 2020 Somebody",
                "Copyright 2017 Other",
                "Copyright 2018 Me",
                "Copyright 2021 by Another",
                "Copyright Someone Else",
                "Definitions from https://example.org/source/a/b.h.auto.html",
                "Ported from the C library `lib`.",
                "See https://example.org/spec. The implementation is ported from <https://example.org/code>.",
                "See https://github.com/me/other/blob/main/a.c. It is GPL.",
                "This is a line-by-line port of Somebody's implementation in C++, <https://example.org>.",
                "file LICENSE-THIRD-PARTY",
                "file src/copied/LICENSE",
                "https://github.com/other/project/blob/main/src/table.c#L5",
                "mov r0, r1 @ Ported from C#",
            ]
        );
    }
}
