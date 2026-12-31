//! The files a user's flags give a compiler or linker to read. No
//! compiler reports these as it does the headers it reads.

use crate::Dialect;
#[cfg(verus_only)]
use crate::lower::words;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::char::to_ascii_lowercase;

/// Options that read the file given after their `=` or `:`, in lower
/// case and without the leading dashes or slash. The rest of an option
/// that starts with `-T` is a linker script too.
pub const READ: [&str; 53] = [
    // Compilers.
    "config",
    "fauto-profile",
    "fcodegen-data-use",
    "fexperimental-sanitize-metadata-ignorelist",
    "fmemory-profile-use",
    "fmodule-map-file",
    "fms-secure-hotpatch-functions-file",
    "fpass-plugin",
    "fplugin",
    "fprofile-instr-use",
    "fprofile-list",
    "fprofile-remapping-file",
    "fprofile-sample-use",
    "fprofile-use",
    "frandomize-layout-seed-file",
    "fsanitize-blacklist",
    "fsanitize-coverage-allowlist",
    "fsanitize-coverage-ignorelist",
    "fsanitize-ignorelist",
    "fsanitize-system-ignorelist",
    "fuse-ld",
    "fxray-always-instrument",
    "fxray-attr-list",
    "fxray-never-instrument",
    "ld-path",
    "specs",
    "warning-suppression-mappings",
    // `ld` of GNU, LLVM and Apple.
    "call-graph-ordering-file",
    "cs-profile-path",
    "default-script",
    "dynamic-list",
    "export-dynamic-symbol-list",
    "in-implib",
    "irpgo-profile",
    "just-symbols",
    "load-pass-plugin",
    "lto-cs-profile-file",
    "lto-sample-profile",
    "mri-script",
    "plugin",
    "remap-inputs-file",
    "retain-symbols-file",
    "script",
    "section-ordering-file",
    "symbol-ordering-file",
    "version-script",
    // `link.exe`.
    "def",
    "manifestinput",
    "natvis",
    "order",
    "sourcelink",
    "stub",
    "wholearchive",
];

/// Options that name a directory for a linker to look in, like `-L`.
pub const SEARCH: [&str; 2] = ["library-directory", "library-path"];

/// Options whose next word names no file to read. Most write it, and a
/// file that every run writes anew must not call for another run;
/// `-install_name` names the installed copy of what the link makes.
pub const WRITTEN: [&str; 13] = [
    "aux-info",
    "base-file",
    "dependency-file",
    "dependency_info",
    "install_name",
    "map",
    "mf",
    "mj",
    "object_path_lto",
    "out-implib",
    "output-def",
    "reproduce",
    "serialize-diagnostics",
];

verus! {

/// How many characters of `text` come before the first `a` or `b`.
pub open spec fn upto(text: Seq<char>, a: char, b: char) -> int
    decreases text.len(),
{
    if text.len() == 0 || text[0] == a || text[0] == b {
        0
    } else {
        1 + upto(text.skip(1), a, b)
    }
}

/// The parts of `text` between its commas.
pub open spec fn parts(text: Seq<char>) -> Seq<Seq<char>>
    decreases text.len(),
{
    let end = upto(text, ',', ',');
    if 0 <= end < text.len() {
        seq![text.take(end)] + parts(text.skip(end + 1))
    } else {
        seq![text]
    }
}

/// The words a tool sees for `flag`: `-Wl,` and the like pass on the
/// words between their commas, and `-Xlinker` and the like the next flag.
pub open spec fn passed(flag: Seq<char>) -> Seq<Seq<char>> {
    if flag.len() > 3 && flag[0] == '-' && flag[1] == 'W' && flag[3] == ',' {
        parts(flag.skip(4))
    } else if flag.len() > 1 && flag[0] == '-' && flag[1] == 'X' {
        seq![]
    } else {
        seq![flag]
    }
}

pub open spec fn all_passed(flags: Seq<Seq<char>>) -> Seq<Seq<char>>
    decreases flags.len(),
{
    if flags.len() == 0 {
        seq![]
    } else {
        all_passed(flags.drop_last()) + passed(flags.last())
    }
}

pub open spec fn is_option(dialect: Dialect, word: Seq<char>) -> bool {
    word.len() > 0 && (word[0] == '-' || dialect is Msvc && word[0] == '/')
}

/// `option` without its leading dashes or slash.
pub open spec fn bare(option: Seq<char>) -> Seq<char>
    decreases option.len(),
{
    if option.len() > 0 && (option[0] == '-' || option[0] == '/') {
        bare(option.skip(1))
    } else {
        option
    }
}

pub open spec fn same_name(a: Seq<char>, b: Seq<char>) -> bool {
    a.len() == b.len() && forall|i: int|
        0 <= i < a.len() ==> to_ascii_lowercase(#[trigger] a[i]) == to_ascii_lowercase(b[i])
}

pub open spec fn lists(table: Seq<&str>, name: Seq<char>) -> bool {
    exists|i: int| 0 <= i < table.len() && same_name((#[trigger] table[i])@, name)
}

/// The text of `word` that may name a file the tool reads: what follows
/// an option of `read` or `-T`, or all of a word that is no option.
pub open spec fn operand(dialect: Dialect, word: Seq<char>, read: Seq<&str>) -> Seq<char> {
    let end = upto(word, '=', ':');
    if !is_option(dialect, word) {
        word
    } else if end < word.len() && lists(read, bare(word.take(end))) {
        word.skip(end + 1)
    } else if word.len() > 1 && word[1] == 'T' {
        word.skip(2)
    } else {
        seq![]
    }
}

/// `text` without the `@` that a response file's name follows.
pub open spec fn unmarked(text: Seq<char>) -> Seq<char> {
    if text.len() > 0 && text[0] == '@' {
        text.skip(1)
    } else {
        text
    }
}

/// Exclude the next word after an option in `written` unless it is
/// an option or a response file. Tools expand a response file before
/// taking an output name from it. MSVC has no separate operand here.
pub open spec fn named(
    dialect: Dialect, words: Seq<Seq<char>>, read: Seq<&str>, written: Seq<&str>,
) -> Seq<Seq<char>>
    decreases words.len(),
{
    if words.len() == 0 {
        seq![]
    } else {
        let before = named(dialect, words.drop_last(), read, written);
        let follows = dialect is GnuLike && !is_option(dialect, words.last()) && words.len() > 1
            && is_option(dialect, words[words.len() - 2])
            && lists(written, bare(words[words.len() - 2]));
        let name = operand(dialect, words.last(), read);
        let response = name.len() > 0 && name[0] == '@';
        let text = unmarked(name);
        if (follows && !response) || text.len() == 0 {
            before
        } else {
            before.push(text)
        }
    }
}

/// Whether `word` is an option that takes its directory from a later word.
/// `-l` is another one, so `-L` cannot be in a table.
pub open spec fn takes_directory(word: Seq<char>) -> bool {
    is_option(Dialect::GnuLike, word) && (word.len() == 2 && word[1] == 'L' || lists(
        SEARCH@,
        bare(word),
    ))
}

/// Whether an option among `words` may take its directory from a later word.
pub open spec fn awaits(words: Seq<Seq<char>>) -> bool
    decreases words.len(),
{
    words.len() > 0 && (awaits(words.drop_last()) || takes_directory(words.last()))
}

/// The directory in which `word` may tell a linker to look. If one is
/// `awaited`, that is any word that is no option: the drivers may move the
/// words between an option and its operand.
pub open spec fn directory(word: Seq<char>, awaited: bool) -> Seq<char> {
    let end = upto(word, '=', '=');
    if !is_option(Dialect::GnuLike, word) {
        if awaited { word } else { seq![] }
    } else if word.len() > 1 && word[1] == 'L' {
        word.skip(2)
    } else if end < word.len() && lists(SEARCH@, bare(word.take(end))) {
        word.skip(end + 1)
    } else {
        seq![]
    }
}

pub open spec fn directories(words: Seq<Seq<char>>) -> Seq<Seq<char>>
    decreases words.len(),
{
    if words.len() == 0 {
        seq![]
    } else {
        let before = directories(words.drop_last());
        let dir = directory(words.last(), awaits(words.drop_last()));
        if dir.len() == 0 { before } else { before.push(dir) }
    }
}

fn find(text: &str, a: char, b: char) -> (end: usize)
    ensures
        end == upto(text@, a, b),
        end <= text@.len(),
{
    let mut end = 0;
    assert(text@.skip(0) =~= text@);
    for c in iter: text.chars()
        invariant
            iter.seq() == text@,
            end == iter.index(),
            end + upto(text@.skip(end as int), a, b) == upto(text@, a, b),
    {
        if c == a || c == b {
            return end;
        }
        assert(text@.skip(end as int).skip(1) =~= text@.skip(end + 1));
        end += 1;
    }
    end
}

fn push(texts: &mut Vec<String>, text: &str)
    ensures
        words(final(texts)@) == words(old(texts)@).push(text@),
{
    texts.push(text.to_owned());
    assert(words(texts@) =~= words(old(texts)@).push(text@));
}

fn push_parts(list: &str, texts: &mut Vec<String>)
    ensures
        words(final(texts)@) == words(old(texts)@) + parts(list@),
{
    let mut rest = list;
    loop
        invariant
            words(texts@) + parts(rest@) == words(old(texts)@) + parts(list@),
        decreases rest@.len(),
    {
        let len = rest.unicode_len();
        let end = find(rest, ',', ',');
        let ghost before = words(texts@);
        let ghost text = rest@;
        if end == len {
            push(texts, rest);
            assert(before + seq![text] =~= before.push(text));
            return;
        }
        push(texts, rest.substring_char(0, end));
        rest = rest.substring_char(end + 1, len);
        proof {
            assert(text[0..end as int] =~= text.take(end as int));
            assert(rest@ =~= text.skip(end + 1));
            assert(before + (seq![text.take(end as int)] + parts(rest@)) =~= before.push(
                text.take(end as int),
            ) + parts(rest@));
        };
    }
}

fn starts_option(dialect: Dialect, word: &str) -> (answer: bool)
    ensures
        answer == is_option(dialect, word@),
{
    word.unicode_len() > 0 && (word.get_char(0) == '-' || matches!(dialect, Dialect::Msvc)
        && word.get_char(0) == '/')
}

fn is_listed(table: &[&str], option: &str) -> (listed: bool)
    ensures
        listed == lists(table@, bare(option@)),
{
    let mut name = option;
    while name.unicode_len() > 0 && (name.get_char(0) == '-' || name.get_char(0) == '/')
        invariant
            bare(name@) == bare(option@),
        decreases name@.len(),
    {
        let ghost whole = name@;
        name = name.substring_char(1, name.unicode_len());
        assert(name@ =~= whole.skip(1));
    }
    let len = name.unicode_len();
    let mut at = 0;
    while at < table.len()
        invariant
            at <= table.len(),
            len == name@.len(),
            name@ == bare(option@),
            forall|i: int| 0 <= i < at ==> !same_name((#[trigger] table@[i])@, name@),
        decreases table.len() - at,
    {
        let known = table[at];
        if known.unicode_len() == len {
            let mut i = 0;
            while i < len && known.get_char(i).eq_ignore_ascii_case(&name.get_char(i))
                invariant
                    i <= len,
                    len == name@.len(),
                    len == known@.len(),
                    forall|j: int|
                        0 <= j < i ==> to_ascii_lowercase(#[trigger] known@[j])
                            == to_ascii_lowercase(name@[j]),
                decreases len - i,
            {
                i += 1;
            }
            if i == len {
                assert(same_name(table@[at as int]@, name@));
                return true;
            }
        }
        at += 1;
    }
    false
}

fn operand_of<'a>(dialect: Dialect, word: &'a str, read: &[&str]) -> (text: &'a str)
    ensures
        text@ == operand(dialect, word@, read@),
{
    if !starts_option(dialect, word) {
        return word;
    }
    let len = word.unicode_len();
    let end = find(word, '=', ':');
    proof {
        assert(word@[0..end as int] =~= word@.take(end as int));
        assert(len >= 2 ==> word@[2..len as int] =~= word@.skip(2));
        assert(end < len ==> word@[end + 1..len as int] =~= word@.skip(end + 1));
        assert(word@[len as int..len as int] =~= seq![]);
    }
    if end < len && is_listed(read, word.substring_char(0, end)) {
        word.substring_char(end + 1, len)
    } else if len > 1 && word.get_char(1) == 'T' {
        word.substring_char(2, len)
    } else {
        word.substring_char(len, len)
    }
}

fn pass_all(flags: &[String]) -> (texts: Vec<String>)
    ensures
        words(texts@) == all_passed(words(flags@)),
{
    let mut texts: Vec<String> = Vec::new();
    for flag in iter: flags
        invariant
            words(texts@) == all_passed(words(flags@.take(iter.index()))),
    {
        proof {
            let seen = words(flags@.take(iter.index() + 1));
            assert(seen.drop_last() =~= words(flags@.take(iter.index())));
            assert(seen.last() == flag@);
        }
        let len = flag.as_str().unicode_len();
        let ghost before = words(texts@);
        if len > 3 && flag.as_str().get_char(0) == '-' && flag.as_str().get_char(1) == 'W'
            && flag.as_str().get_char(3) == ',' {
            let list = flag.as_str().substring_char(4, len);
            assert(list@ =~= flag@.skip(4));
            push_parts(list, &mut texts);
        } else if len > 1 && flag.as_str().get_char(0) == '-' && flag.as_str().get_char(1) == 'X' {
            assert(before + Seq::<Seq<char>>::empty() =~= before);
        } else {
            push(&mut texts, flag.as_str());
            assert(before + seq![flag@] =~= before.push(flag@));
        }
    }
    assert(flags@.take(flags@.len() as int) =~= flags@);
    texts
}

fn name_all(
    dialect: Dialect, flags: &[String], read: &[&str], written: &[&str],
) -> (names: Vec<String>)
    ensures
        words(names@) == named(dialect, all_passed(words(flags@)), read@, written@),
{
    let texts = pass_all(flags);
    let mut names: Vec<String> = Vec::new();
    let mut follows = false;
    for word in iter: &texts
        invariant
            iter.seq() == texts@.map_values(|t: String| &t),
            words(names@) == named(dialect, words(texts@.take(iter.index())), read@, written@),
            follows == (dialect is GnuLike && iter.index() > 0 && is_option(
                dialect,
                texts@[iter.index() - 1]@,
            ) && lists(written@, bare(texts@[iter.index() - 1]@))),
    {
        proof {
            let seen = words(texts@.take(iter.index() + 1));
            assert(seen.drop_last() =~= words(texts@.take(iter.index())));
            assert(seen.last() == word@);
        }
        let mut text = operand_of(dialect, word.as_str(), read);
        let response = text.unicode_len() > 0 && text.get_char(0) == '@';
        if response {
            let ghost marked = text@;
            text = text.substring_char(1, text.unicode_len());
            assert(text@ =~= marked.skip(1));
        }
        let option = starts_option(dialect, word.as_str());
        if (option || response || !follows) && text.unicode_len() > 0 {
            push(&mut names, text);
        }
        follows = matches!(dialect, Dialect::GnuLike) && option && is_listed(written, word.as_str());
    }
    assert(texts@.take(texts@.len() as int) =~= texts@);
    names
}

/// What `flags` may name as files to read, each spelled as in its flag.
/// A name can stand for something else, such as a symbol, so the planner
/// keeps those that are files.
#[must_use]
pub fn flag_files(dialect: Dialect, flags: &[String]) -> (names: Vec<String>)
    ensures
        words(names@) == named(dialect, all_passed(words(flags@)), READ@, WRITTEN@),
{
    name_all(dialect, flags, &READ, &WRITTEN)
}

fn directory_of(word: &str, awaited: bool) -> (dir: &str)
    ensures
        dir@ == directory(word@, awaited),
{
    let len = word.unicode_len();
    if !starts_option(Dialect::GnuLike, word) {
        assert(word@[len as int..len as int] =~= seq![]);
        return if awaited { word } else { word.substring_char(len, len) };
    }
    let end = find(word, '=', '=');
    proof {
        assert(word@[0..end as int] =~= word@.take(end as int));
        assert(len >= 2 ==> word@[2..len as int] =~= word@.skip(2));
        assert(end < len ==> word@[end + 1..len as int] =~= word@.skip(end + 1));
        assert(word@[len as int..len as int] =~= seq![]);
    }
    if len > 1 && word.get_char(1) == 'L' {
        word.substring_char(2, len)
    } else if end < len && is_listed(&SEARCH, word.substring_char(0, end)) {
        word.substring_char(end + 1, len)
    } else {
        word.substring_char(len, len)
    }
}

/// The directories in which `flags` may tell a GNU linker to look for the
/// scripts that they name, each spelled as in its flag. The linker takes the
/// first script that is there. Which of these come first, and which are no
/// directories, is its to say.
#[must_use]
pub fn search_dirs(dialect: Dialect, flags: &[String]) -> (dirs: Vec<String>)
    ensures
        words(dirs@) == match dialect {
            Dialect::GnuLike => directories(all_passed(words(flags@))),
            Dialect::Msvc => seq![],
        },
{
    let mut dirs: Vec<String> = Vec::new();
    assert(words(dirs@) =~= seq![]);
    if matches!(dialect, Dialect::Msvc) {
        return dirs;
    }
    let texts = pass_all(flags);
    let mut awaited = false;
    for word in iter: &texts
        invariant
            iter.seq() == texts@.map_values(|t: String| &t),
            words(dirs@) == directories(words(texts@.take(iter.index()))),
            awaited == awaits(words(texts@.take(iter.index()))),
    {
        proof {
            let seen = words(texts@.take(iter.index() + 1));
            assert(seen.drop_last() =~= words(texts@.take(iter.index())));
            assert(seen.last() == word@);
        }
        let dir = directory_of(word.as_str(), awaited);
        if dir.unicode_len() > 0 {
            push(&mut dirs, dir);
        }
        awaited = awaited || starts_option(Dialect::GnuLike, word.as_str()) && (
        word.as_str().unicode_len() == 2 && word.as_str().get_char(1) == 'L' || is_listed(
            &SEARCH,
            word.as_str(),
        ));
    }
    assert(texts@.take(texts@.len() as int) =~= texts@);
    dirs
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dialect: Dialect, flags: &[&str]) -> Vec<String> {
        let flags: Vec<String> = flags.iter().map(|&flag| flag.to_owned()).collect();
        flag_files(dialect, &flags)
    }

    #[test]
    fn a_file_is_named_in_each_spelling_that_reads_it() {
        for (flags, named) in [
            (&["@flags.rsp"][..], &["flags.rsp"][..]),
            (&["-specs=a.specs", "--config=a.cfg"], &["a.specs", "a.cfg"]),
            (&["-fsanitize-ignorelist=a.txt"], &["a.txt"]),
            (
                &["-fplugin=a.so", "-fprofile-use=a.profdata"],
                &["a.so", "a.profdata"],
            ),
            (&["-T", "a.ld"], &["a.ld"]),
            (&["-Ta.ld", "-Wl,-Tb.ld"], &["a.ld", "b.ld"]),
            (&["-Wl,-T,a.ld,--gc-sections"], &["a.ld"]),
            (&["-Wl,--version-script=a=b:c.map"], &["a=b:c.map"]),
            (
                &["-Wl,--version-script=mód.map,--script=日本.ld"],
                &["mód.map", "日本.ld"],
            ),
            (&["-Wl,--dynamic-list,a.txt"], &["a.txt"]),
            (
                &["-Xlinker", "-order_file", "-Xlinker", "a.txt"],
                &["a.txt"],
            ),
            (
                &["-Wl,-sectcreate,__TEXT,__info_plist,Info.plist"],
                &["__TEXT", "__info_plist", "Info.plist"],
            ),
            (&["-Wl,--whole-archive", "/lib/liba.a"], &["/lib/liba.a"]),
            (&["-Wl,-Map", "-Wl,-T,a.ld"], &["a.ld"]),
            (&["-O", "@flags.rsp"], &["flags.rsp"]),
            (&["-aux-info", "@args.rsp"], &["args.rsp"]),
            (&["-MF", "@args.rsp"], &["args.rsp"]),
            (&["-Wl,-Map,@args.rsp"], &["args.rsp"]),
        ] {
            assert_eq!(files(Dialect::GnuLike, flags), named, "{flags:?}");
        }
        assert_eq!(
            files(
                Dialect::Msvc,
                &[
                    "/DEF:C:\\a.def",
                    "-order:@b.txt",
                    "/WX",
                    "/MAP",
                    "c.res",
                    "/Ox"
                ]
            ),
            ["C:\\a.def", "b.txt", "c.res"]
        );
    }

    #[test]
    fn a_file_a_flag_writes_is_not_named() {
        for flags in [
            &["-Wl,-Map=a.map"][..],
            &["-Wl,-Map,a.map"],
            &["-Xlinker", "--Map", "-Xlinker", "a.map"],
            &["-Wl,--out-implib,a.lib", "-Wl,--output-def,a.def"],
            &["-Wl,-install_name,/usr/local/lib/liba.dylib"],
            &["-MF", "a.d"],
            &["-O2", "-Wall", "-DNAME=a.txt", "-fopt-info-vec=a.txt"],
        ] {
            assert!(files(Dialect::GnuLike, flags).is_empty(), "{flags:?}");
        }
        assert!(files(Dialect::Msvc, &["/MAP:a.map", "/PDB:a.pdb"]).is_empty());
    }

    #[test]
    fn a_linker_looks_in_the_directories_of_its_flags() {
        let flags = [
            "main.o",
            "-Lone",
            "-L",
            "two",
            "-Wl,-L,three,--library-path=four",
            "-Xlinker",
            "-L",
            "-Xlinker",
            "five",
            "-lm",
            "--library-directory=six",
            "-Wl,--gc-sections",
            // The compiler passes `-u main` on before both.
            "-Wl,-L",
            "-u",
            "main",
            "-Wl,seven",
        ]
        .map(str::to_owned);
        assert_eq!(
            search_dirs(Dialect::GnuLike, &flags),
            [
                "one", "two", "three", "four", "five", "six", "main", "seven"
            ]
        );
        assert!(search_dirs(Dialect::Msvc, &flags).is_empty());
        let none = ["-l", "m", "-Wl,-rpath,lib"].map(str::to_owned);
        assert!(search_dirs(Dialect::GnuLike, &none).is_empty());
    }
}
