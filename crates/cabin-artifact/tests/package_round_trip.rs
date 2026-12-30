//! The benign counterpart to the hostile corpus: every archive
//! `cabin package` can legitimately produce must extract, with wide
//! margin under every extraction cap.
//!
//! This runs on every platform CI builds (the workspace test job is
//! a matrix over them), which is what covers the
//! platform-specific half of extraction: Windows resolves `..`,
//! drive prefixes, and `\` differently from POSIX, so the path rules
//! must hold on both.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use assert_fs::TempDir;
use cabin_artifact::{SafeExtractOptions, safe_extract_zip};
use cabin_package::archive::{
    MAX_ENTRIES, MAX_PATH_BYTES, PackageFile, build_zip, collect_package_files,
};

/// The byte caps `cabin-artifact` enforces, restated here so the
/// margin assertions read against the real contract.  A change to
/// either side has to be a deliberate edit to both.
const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;
const RATIO_FLOOR_BYTES: u64 = 64 * 1024 * 1024;

fn examples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples")
}

/// Every directory under `examples/` that holds a `cabin.toml`,
/// including workspace roots (a workspace root is packageable as a
/// tree even when `cabin package` would want `--manifest-path`; the
/// archive writer and the extractor are what this test exercises).
fn example_packages() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(examples_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.join("cabin.toml").is_file() {
            out.push(path);
        }
    }
    out.sort();
    assert!(out.len() > 10, "expected the examples tree, found {out:?}");
    out
}

/// Metrics of one archive, measured against the caps.
struct Metrics {
    entries: usize,
    longest_path: usize,
    largest_entry: u64,
    decompressed: u64,
    compressed: u64,
}

fn measure(files: &[PackageFile], bytes: &[u8]) -> Metrics {
    let decompressed = files
        .iter()
        .map(|f| fs::metadata(&f.abs_path).unwrap().len())
        .sum();
    Metrics {
        entries: files.len(),
        longest_path: files.iter().map(|f| f.rel_path.len()).max().unwrap_or(0),
        largest_entry: files
            .iter()
            .map(|f| fs::metadata(&f.abs_path).unwrap().len())
            .max()
            .unwrap_or(0),
        decompressed,
        compressed: bytes.len() as u64,
    }
}

#[test]
fn every_example_round_trips_with_wide_margin_under_the_caps() {
    for package in example_packages() {
        let name = package.file_name().unwrap().to_string_lossy().into_owned();
        let files = collect_package_files(&package, None, &[]).unwrap();
        let bytes = build_zip(&files, None).unwrap();
        let metrics = measure(&files, &bytes);

        // Each cap, checked directly against the archive's own
        // metric rather than by re-running extraction with scaled
        // limits: the ratio floor would otherwise mask the ratio.
        assert!(
            metrics.entries * 10 <= MAX_ENTRIES,
            "{name}: {} entries leaves under 10x margin below {MAX_ENTRIES}",
            metrics.entries
        );
        assert!(
            metrics.longest_path * 2 <= MAX_PATH_BYTES,
            "{name}: longest path {} leaves under 2x margin below {MAX_PATH_BYTES}",
            metrics.longest_path
        );
        assert!(
            metrics.largest_entry * 100 <= MAX_ENTRY_BYTES,
            "{name}: largest entry {} leaves under 100x margin below {MAX_ENTRY_BYTES}",
            metrics.largest_entry
        );
        // The whole-stream cap is `max(32 x compressed, 64 MiB)`, so
        // the floor is what a small archive is measured against.  The
        // largest example carries a real library's sources (zlib's,
        // about 1 MiB) and sits well over an order of magnitude below it.
        assert!(
            metrics.decompressed * 50 <= RATIO_FLOOR_BYTES,
            "{name}: {} decompressed bytes leaves under 50x margin below the {RATIO_FLOOR_BYTES}-byte floor",
            metrics.decompressed
        );
        assert!(metrics.compressed > 0, "{name}: empty archive");

        // The proof that matters: the archive the packager wrote
        // extracts under the production caps.
        let dir = TempDir::new().unwrap();
        let archive = dir.path().join("pkg.zip");
        fs::write(&archive, &bytes).unwrap();
        let dest = dir.path().join("out");
        fs::create_dir_all(&dest).unwrap();
        safe_extract_zip(&archive, &dest, SafeExtractOptions::default())
            .unwrap_or_else(|err| panic!("{name}: packaged archive failed to extract: {err}"));

        assert!(
            dest.join("cabin.toml").is_file(),
            "{name}: extracted tree has no root cabin.toml"
        );
        for file in &files {
            assert!(
                dest.join(&file.rel_path).is_file(),
                "{name}: {} missing from the extracted tree",
                file.rel_path
            );
        }
    }
}

/// Every file below `root`, whether or not Cabin would package it.
fn files_under(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let name = path.strip_prefix(root).unwrap().to_str().unwrap();
            files.insert(
                name.replace(std::path::MAIN_SEPARATOR, "/"),
                fs::read(&path).unwrap(),
            );
        }
    }
    files
}

/// A published archive never changes, so a rule that newer extractors
/// add must still let it through.  `cabin package` wrote this one before
/// 0.19.0, with names close to those the rules refuse: never write it
/// again.  Packing its files again must keep each of them, too.
#[test]
fn an_archive_written_by_an_earlier_cabin_still_extracts_whole() {
    let every_byte: Vec<u8> = (0..=255).collect();
    let manifest = r#"[package]
name = "example/frozen"
version = "0.1.0"
license = "MIT"
c-standard = "c11"

[target.frozen]
type = "library"
sources = ["src/frozen.c"]
include-dirs = ["include"]
"#;
    let expected: [(&str, &[u8]); 20] = [
        (".clang-format", b"BasedOnStyle: LLVM\n"),
        (".gitignore", b"near an excluded name\n"),
        ("Build/notes.txt", b"near an excluded name\n"),
        ("LICENSE", b"MIT\n"),
        ("buildx/a/b/c/d/e/.hidden.d", b"near an excluded name\n"),
        ("buildx/build.ninja.in", b"near an excluded name\n"),
        ("cabin.toml", manifest.as_bytes()),
        ("data/COM10.txt", b"near a reserved name\n"),
        ("data/a+b=c@1,2;(x)&'~!$%#[]{}^`.txt", b"punctuation\n"),
        ("data/auxiliary.c", b"\n"),
        ("data/bytes.bin", &every_byte),
        ("data/cabin~1.toml", b"near a short name\n"),
        ("data/crlf.txt", b"a\r\nb\r\n"),
        ("data/empty", b""),
        ("data/notes.aux", b"near a reserved name\n"),
        // Names that no filesystem spells another way.
        ("data/stra\u{df}e \u{65e5}\u{672c}.txt", b"not ascii\n"),
        ("docs/read me.txt", b"a space\n"),
        ("include/a.gch.h", b"\n"),
        ("include/frozen/frozen.h", b"int frozen(void);\n"),
        ("src/frozen.c", b"int frozen(void) { return 1; }\n"),
    ];
    let expected = BTreeMap::from(expected.map(|(name, body)| (name.to_owned(), body.to_vec())));

    let mut archive = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/example-frozen-0.1.0.zip"),
    )
    .unwrap();
    for _ in 0..2 {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("package.zip");
        let dest = dir.path().join("out");
        fs::write(&file, &archive).unwrap();
        safe_extract_zip(&file, &dest, SafeExtractOptions::default()).unwrap();
        assert_eq!(files_under(&dest), expected);
        archive = build_zip(&collect_package_files(&dest, None, &[]).unwrap(), None).unwrap();
    }
}
