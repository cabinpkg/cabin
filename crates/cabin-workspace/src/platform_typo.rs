//! Hints for `cfg(...)` values that look misspelled.
//!
//! Any value is valid, because Cabin does not know every platform, so
//! a value that looks misspelled is only worth a warning.

use cabin_core::{Condition, ConditionKey};
use vstd::prelude::*;

/// A hint for each test in `condition` whose value looks misspelled.
/// Compiler names are a closed set, which parsing checks, and manifest
/// parsing checks feature names.
///
/// Verus proves which tests there are, but cannot check the iterator
/// adapters; `every_misspelled_test_is_found` covers what is kept.
pub fn platform_typos(condition: &Condition) -> impl Iterator<Item = String> {
    let tests = condition.platform_tests().into_iter();
    tests.filter_map(|(key, value)| {
        let meant = suggestion(key, value)?;
        let key = key.as_str();
        Some(format!(
            "`{key} = \"{value}\"` looks misspelled; did you mean `{key} = \"{meant}\"`?"
        ))
    })
}

/// What `value` probably should have been, or `None` if it may well
/// be a platform that Cabin does not know.
///
/// Other tools call some platforms by another name.  Otherwise `value`
/// has to be a common value in another letter case, with spaces around
/// it, or with a slip of the keyboard ([`is_slip`]).
///
/// Verus has no model of the string functions this uses.
/// `suggests_only_unambiguous_platform_values` covers each case.
fn suggestion(key: ConditionKey, value: &str) -> Option<&'static str> {
    let lower = value.trim().to_ascii_lowercase();
    let (aliases, common): (&[(&str, &str)], &[&str]) = match key {
        ConditionKey::Os => (
            &[
                ("darwin", "macos"),
                ("macosx", "macos"),
                ("osx", "macos"),
                ("win32", "windows"),
            ],
            &[
                "android",
                "dragonfly",
                "freebsd",
                "ios",
                "linux",
                "macos",
                "netbsd",
                "openbsd",
                "windows",
            ],
        ),
        ConditionKey::Arch => (
            &[
                ("amd64", "x86_64"),
                ("arm64", "aarch64"),
                ("i386", "x86"),
                ("x86-64", "x86_64"),
                ("i686", "x86"),
            ],
            &[
                "aarch64",
                "arm",
                "loongarch64",
                "powerpc64",
                "riscv64",
                "wasm32",
                "x86",
                "x86_64",
            ],
        ),
        ConditionKey::Family => (&[], &["unix", "wasm", "windows"]),
        ConditionKey::Env => (&[], &["apple", "gnu", "msvc", "musl"]),
        ConditionKey::Abi => (&[], &["eabi", "eabihf", "macabi"]),
        ConditionKey::Endian => (&[], &["big", "little"]),
        ConditionKey::Target => (&[], &[]),
    };
    if let Some((_, known)) = aliases.iter().find(|(name, _)| *name == lower) {
        return Some(known);
    }
    if let Some(known) = common.iter().find(|known| **known == lower) {
        return (lower != value).then_some(known);
    }
    common
        .iter()
        .find(|known| is_slip(known.as_bytes(), lower.as_bytes()))
        .copied()
}

verus! {

/// Whether `value` is `known` without its byte `at`, or with that byte and
/// a different one after it swapped.
spec fn slips_at(known: Seq<u8>, value: Seq<u8>, at: int) -> bool {
    &&& 0 <= at < known.len()
    &&& value == known.remove(at) || {
        &&& at + 1 < known.len()
        &&& known[at] != known[at + 1]
        &&& value == known.update(at, known[at + 1]).update(at + 1, known[at])
    }
}

/// Whether `value` is `known` with one byte left out or two neighbors
/// swapped, and long enough to be sure: `abi` could stand for `oabi` as
/// well as `eabi`, but of the longer names in rustc's targets, none is a
/// slip of a common one.  Real names do differ by another letter or one
/// more: `wasi`, `kfreebsd`, `nextbsd`.
fn is_slip(known: &[u8], value: &[u8]) -> (slip: bool)
    ensures slip == (value.len() > 3 && exists|at: int| slips_at(known@, value@, at)),
{
    if value.len() <= 3 {
        return false;
    }
    let mut at = 0;
    while at < known.len() && at < value.len() && known[at] == value[at]
        invariant
            at <= known.len(),
            at <= value.len(),
            forall|i: int| 0 <= i < at ==> known@[i] == value@[i],
        decreases known.len() - at,
    {
        at += 1;
    }
    if at == known.len() {
        proof {
            assert forall|i: int| slips_at(known@, value@, i) implies false by {
                assert(known@[i] == value@[i]);
            }
        }
        return false;
    }
    let left_out = known.split_at(at + 1).1 == value.split_at(at).1;
    let swapped = at + 1 < known.len() && at + 1 < value.len() && known[at] == value[at + 1]
        && known[at + 1] == value[at] && known.split_at(at + 2).1 == value.split_at(at + 2).1;
    proof {
        let (k, v, at) = (known@, value@, at as int);
        assert(left_out ==> k.skip(at + 1) =~= v.skip(at));
        assert(swapped ==> k.skip(at + 2) =~= v.skip(at + 2));
        if left_out {
            assert forall|i: int| at <= i < v.len() implies v[i] == k[i + 1] by {
                assert(v.skip(at)[i - at] == k.skip(at + 1)[i - at]);
            }
            assert(v =~= k.remove(at));
            assert(slips_at(k, v, at));
        }
        if swapped {
            assert forall|i: int| at + 2 <= i < v.len() implies v[i] == k[i] by {
                assert(v.skip(at + 2)[i - at - 2] == k.skip(at + 2)[i - at - 2]);
            }
            assert(v =~= k.update(at, k[at + 1]).update(at + 1, k[at]));
            assert(slips_at(k, v, at));
        }
        assert forall|i: int| slips_at(k, v, i) implies left_out || swapped by {
            if v == k.remove(i) {
                assert(v.skip(at) =~= k.skip(at + 1));
            } else {
                assert(v.skip(at + 2) =~= k.skip(at + 2));
            }
        }
    }
    left_out || swapped
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;
    use cabin_core::TargetPlatform;

    fn suggest(key: &str, value: &str) -> Option<&'static str> {
        suggestion(key.parse().unwrap(), value)
    }

    #[test]
    fn suggests_only_unambiguous_platform_values() {
        for (key, value, meant) in [
            // Two swapped letters, or one left out, at any place.
            ("os", "iwndows", "windows"),
            ("os", "windosw", "windows"),
            ("os", "linx", "linux"),
            ("os", "ndroid", "android"),
            ("os", "maos", "macos"),
            ("arch", "aarch46", "aarch64"),
            ("family", "unxi", "unix"),
            ("env", "msul", "musl"),
            ("abi", "eabih", "eabihf"),
            ("endian", "ltitle", "little"),
            // Another letter case or spaces, alone or with a slip.
            ("os", "linux ", "linux"),
            ("arch", " Arch64", "aarch64"),
            ("os", "Windows", "windows"),
            ("os", "Windosw", "windows"),
            ("env", "GNU", "gnu"),
            ("endian", "Big", "big"),
            // What other tools call it.
            ("os", "darwin", "macos"),
            ("os", "OSX", "macos"),
            ("os", "win32", "windows"),
            ("arch", "arm64", "aarch64"),
            ("arch", "amd64", "x86_64"),
            ("arch", "i686", "x86"),
            ("arch", "x86-64", "x86_64"),
        ] {
            assert_eq!(suggest(key, value), Some(meant), "{key} {value:?}");
        }
        for (key, value) in [
            // Not common, and not close to a common value.
            ("os", "solaris"),
            ("os", "plan9"),
            ("os", "unix"),
            ("arch", "riscv128"),
            ("arch", "riscv32"),
            ("arch", "wasm64"),
            ("abi", "sim"),
            ("arch", "SPARC"),
            ("target", "x86_64-unknown-linux-gnv"),
            // Cabin takes them from a triple, or never has such a value.
            ("arch", "x64"),
            ("arch", "I586"),
            // One other letter, or one more.
            ("abi", "oabi"),
            ("family", "wasi"),
            ("arch", "wasm34"),
            ("os", "zos"),
            ("os", "nextbsd"),
            ("os", "linusx"),
            ("os", "kfreebsd"),
            ("arch", "x86_64h"),
            ("arch", "aarch64c"),
            // Two slips.
            ("os", "wnidosw"),
            // A name from a triple that says more than the usual one.
            ("os", "linux-android"),
            ("os", "wasix"),
            ("arch", "powerpc64le"),
            ("arch", "mipsel"),
            ("arch", "armv7"),
            // Too short to be sure.
            ("abi", "abi"),
            ("env", "gn"),
            ("env", "ngu"),
            ("os", ""),
            ("os", "unknown"),
        ] {
            assert_eq!(suggest(key, value), None, "{key} {value:?}");
        }
    }

    /// A value that a platform has must never look misspelled.
    #[test]
    fn no_value_of_a_platform_looks_misspelled() {
        let triples = [
            "aarch64-apple-darwin",
            "aarch64-apple-ios-macabi",
            "aarch64-apple-ios17.0-simulator",
            "aarch64-linux-android",
            "aarch64_be-unknown-linux-gnu",
            "armv7-unknown-linux-gnueabihf",
            "i686-w64-mingw32",
            "loongarch32-unknown-none",
            "loongarch64-unknown-linux-gnu",
            "mips64el-unknown-linux-gnuabi64",
            "powerpc64le-unknown-linux-gnu",
            "riscv32imac-unknown-none-elf",
            "riscv64gc-unknown-linux-gnu",
            "s390x-unknown-linux-gnu",
            "sparc64-unknown-netbsd",
            "thumbv7em-none-eabihf",
            "thumbv7m-none-eabi",
            "wasm32-wasip1",
            "x86_64-pc-windows-msvc",
            "x86_64-unknown-dragonfly",
            "x86_64-unknown-linux-musl",
            "x86_64h-apple-darwin",
        ];
        let platforms = triples
            .iter()
            .map(|triple| TargetPlatform::from_triple(triple).unwrap())
            .chain([TargetPlatform::current()]);
        for platform in platforms {
            for (key, value) in [
                ("os", platform.os),
                ("arch", platform.arch),
                ("family", platform.family),
                ("env", platform.env),
                ("abi", platform.abi),
                ("endian", platform.endian),
                ("target", platform.target),
            ] {
                assert_eq!(suggest(key, &value), None, "{key} {value:?}");
            }
        }
    }

    #[test]
    fn every_misspelled_test_is_found() {
        let condition = Condition::parse_cfg(
            r#"cfg(any(os = "windosw", all(not(any(arch = "x86-64", os = "linux")), os = "linx"), feature = "linuz", cxx = "gcc"))"#,
        )
        .unwrap();
        let typos: Vec<String> = platform_typos(&condition).collect();
        assert_eq!(
            typos,
            [
                r#"`os = "windosw"` looks misspelled; did you mean `os = "windows"`?"#,
                r#"`arch = "x86-64"` looks misspelled; did you mean `arch = "x86_64"`?"#,
                r#"`os = "linx"` looks misspelled; did you mean `os = "linux"`?"#,
            ]
        );
    }
}
