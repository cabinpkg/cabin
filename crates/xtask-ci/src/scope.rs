//! Which surfaces changed relative to `origin/main`, so the expensive
//! checks run only where they can fail.
//!
//! The dangerous direction here is scoping a check OUT of a run that
//! would have failed it - that reports green on a change CI lands red.
//! Every judgment below therefore defaults to "changed" when it
//! cannot tell.

use vstd::prelude::*;

verus! {

pub open spec fn encoded(paths: Seq<String>) -> Seq<char>
    decreases paths.len(),
{
    if paths.len() == 0 {
        Seq::empty()
    } else {
        (encoded(paths.drop_last()) + paths.last()@).push('\0')
    }
}

// Re-encoding must reproduce every character, and no record may hide
// a separator. Even an unterminated final name is kept.
pub open spec fn records(paths: Seq<String>, output: Seq<char>) -> bool {
    &&& forall|i: int| 0 <= i < paths.len() ==> !paths[i]@.contains('\0')
    &&& encoded(paths) == if output.len() == 0 || output.last() == '\0' {
        output
    } else {
        output.push('\0')
    }
}

fn decode(output: &str) -> (paths: Vec<String>)
    ensures records(paths@, output@),
{
    let mut paths = Vec::new();
    let mut path = String::new();
    for c in chars: output.chars()
        invariant
            chars.seq() == output@,
            encoded(paths@) + path@ == output@.take(chars.index()),
            forall|i: int| 0 <= i < paths.len() ==> !paths@[i]@.contains('\0'),
            !path@.contains('\0'),
            path@.len() == 0 <==> chars.index() == 0 || output@[chars.index() - 1] == '\0',
    {
        assert(output@.take(chars.index() + 1) =~= output@.take(chars.index()).push(c));
        if c == '\0' {
            let ghost before = paths@;
            paths.push(path);
            assert(paths@.drop_last() =~= before);
            path = String::new();
        } else {
            path.push(c);
        }
    }
    assert(output@.take(output@.len() as int) =~= output@);
    if !path.is_empty() {
        let ghost before = paths@;
        paths.push(path);
        assert(paths@.drop_last() =~= before);
    }
    paths
}

/// Paths from Git's two NUL-delimited streams, tracked changes first.
#[must_use]
pub fn git_paths(diff: &str, others: &str) -> (paths: Vec<String>)
    ensures
        exists|d: Seq<String>, u: Seq<String>|
            paths@ == d + u && records(d, diff@) && records(u, others@),
{
    let mut paths = decode(diff);
    let mut untracked = decode(others);
    let ghost d = paths@;
    let ghost u = untracked@;
    paths.append(&mut untracked);
    assert(paths@ == d + u && records(d, diff@) && records(u, others@));
    paths
}

} // verus!

/// Which of the gate's two expensive surfaces a change set touches.
#[derive(Debug, PartialEq, Eq)]
pub struct Surfaces {
    pub rust: bool,
    pub website: bool,
}

impl Surfaces {
    /// Everything, which is what an unknown base means: with no merge
    /// base there is nothing to diff against, so the gate runs whole
    /// rather than guessing.
    #[must_use]
    pub fn all() -> Self {
        Self {
            rust: true,
            website: true,
        }
    }
}

/// The surfaces a list of changed paths touches.
///
/// The prefixes are matched at the start of each path: a `crates/`
/// nested deeper (`api/crates/x`) belongs to another workspace
/// and is not a Rust change.
#[must_use]
pub fn surfaces(changed: &[String]) -> Surfaces {
    let any = |prefixes: &[&str]| {
        changed
            .iter()
            .any(|path| prefixes.iter().any(|prefix| path.starts_with(prefix)))
    };
    Surfaces {
        rust: any(&[
            "crates/",
            "examples/",
            // The WAF rules xtask-registry-guard's tests run.
            "infra/core/rules/",
            "Cargo.",
            ".cargo/",
            "rust-toolchain",
        ]),
        website: any(&["website/", "docs/"]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(paths: &[&str]) -> Surfaces {
        surfaces(&paths.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn the_rust_surface_is_matched_by_anchored_prefixes() {
        for path in [
            "crates/cabin/src/lib.rs",
            "examples/hello-c/cabin.toml",
            "infra/core/rules/block-suspicious-paths.txt",
            "Cargo.toml",
            "Cargo.lock",
            ".cargo/config.toml",
            "rust-toolchain.toml",
        ] {
            assert!(of(&[path]).rust, "{path} should be a Rust change");
        }
        for path in [
            "api/crates/x/src/lib.rs",
            "api/src/lib.rs",
            "website/src/pages/index.astro",
            "README.md",
            ".github/workflows/rust.yml",
        ] {
            assert!(!of(&[path]).rust, "{path} should not be a Rust change");
        }
    }

    #[test]
    fn the_website_surface_includes_docs() {
        for path in ["website/package.json", "docs/manifest.md"] {
            assert!(of(&[path]).website, "{path} should be a website change");
        }
        assert!(!of(&["crates/cabin/src/lib.rs"]).website);
        assert!(!of(&["ports-revision"]).website);
        assert!(!of(&["CONTRIBUTING.md"]).website);
    }

    #[test]
    fn an_unknown_base_runs_the_whole_gate() {
        assert_eq!(
            Surfaces::all(),
            Surfaces {
                rust: true,
                website: true,
            }
        );
    }
}
