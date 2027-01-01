//! The fixture corpus: a benign archive produced by the in-tree
//! packaging code must verify, and each adversarial archive must be
//! rejected with its specific reason code.
//!
//! Hostile archives are assembled byte by byte (`assemble`) so every
//! field a general-purpose zip writer would fix up - the
//! general-purpose flags, the central/local agreement, the declared
//! sizes and CRC, the external-attribute type bits - can be set to the
//! exact hostile shape the strict profile forbids.

// The builder writes entry counts, name lengths, and sizes into
// fixed-width zip header fields; the fixtures stay far below the
// u16/u32 field widths, so the narrowing casts are intentional.
#![allow(clippy::cast_possible_truncation)]

use std::assert_matches;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use assert_fs::TempDir;
use assert_fs::prelude::*;
use cabin_registry_verify::{Limits, PendingVersion, Reason, Verdict, VerifyError, inspect};

// Zip record signatures (little-endian on disk).
const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;

/// External attributes for a regular file with `0644` permissions:
/// `S_IFREG | 0o644` in the high 16 bits, matching what `cabin
/// package` emits through the `zip` crate's `System::Unix`.
const REGULAR_FILE_ATTRS: u32 = 0o100_644 << 16;

/// One entry as it will be written into both the local record and the
/// central directory.  Constructed correct, then mutated field by
/// field to craft a specific violation; `assemble` lays the records
/// out contiguously and computes the offsets.
#[derive(Clone)]
struct Entry {
    name: String,
    method: u16,
    gp: u16,
    crc: u32,
    /// Declared compressed size (written verbatim, so a test can lie).
    csize: u32,
    /// Declared uncompressed size (written verbatim, so a test can lie).
    usize_: u32,
    ext_attrs: u32,
    /// The bytes placed in the local record's data area.
    body: Vec<u8>,
    /// Extra-field bytes, written into both headers (the profile bans
    /// any extra field).
    extra: Vec<u8>,
    /// Central-header comment bytes (the profile bans comments).
    comment: Vec<u8>,
    /// When set, the local header's CRC diverges from the central
    /// header's, forcing a local-vs-central disagreement.
    local_crc: Option<u32>,
}

impl Entry {
    /// A deflated entry whose declared sizes, CRC, and UTF-8 flag all
    /// match its contents - the shape `cabin package` emits.
    fn deflated(name: &str, data: &[u8]) -> Self {
        let body = deflate(data);
        Entry {
            name: name.to_owned(),
            method: 8,
            gp: if name.is_ascii() { 0 } else { 0x0800 },
            crc: crc32(data),
            csize: body.len() as u32,
            usize_: data.len() as u32,
            ext_attrs: REGULAR_FILE_ATTRS,
            body,
            extra: Vec::new(),
            comment: Vec::new(),
            local_crc: None,
        }
    }

    /// A stored (uncompressed) entry.
    fn stored(name: &str, data: &[u8]) -> Self {
        Entry {
            name: name.to_owned(),
            method: 0,
            gp: if name.is_ascii() { 0 } else { 0x0800 },
            crc: crc32(data),
            csize: data.len() as u32,
            usize_: data.len() as u32,
            ext_attrs: REGULAR_FILE_ATTRS,
            body: data.to_vec(),
            extra: Vec::new(),
            comment: Vec::new(),
            local_crc: None,
        }
    }
}

/// Raw deflate (method 8) body for `data`, matching the client's
/// `flate2` deflate the verifier decodes.
fn deflate(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(6));
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn crc32(data: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

/// Lay `entries` out as a strict-profile container: local records
/// (contiguous, in order), then the central directory, then the EOCD.
fn assemble(entries: &[Entry]) -> Vec<u8> {
    let mut local = Vec::new();
    let mut offsets = Vec::with_capacity(entries.len());
    for entry in entries {
        offsets.push(local.len() as u32);
        local.extend(LOCAL_SIG.to_le_bytes());
        local.extend(20u16.to_le_bytes()); // version needed
        local.extend(entry.gp.to_le_bytes());
        local.extend(entry.method.to_le_bytes());
        local.extend(0u16.to_le_bytes()); // mod time
        local.extend(0u16.to_le_bytes()); // mod date
        local.extend(entry.local_crc.unwrap_or(entry.crc).to_le_bytes());
        local.extend(entry.csize.to_le_bytes());
        local.extend(entry.usize_.to_le_bytes());
        local.extend((entry.name.len() as u16).to_le_bytes());
        local.extend((entry.extra.len() as u16).to_le_bytes());
        local.extend(entry.name.as_bytes());
        local.extend(&entry.extra);
        local.extend(&entry.body);
    }
    let cd_offset = local.len() as u32;

    let mut central = Vec::new();
    for (entry, offset) in entries.iter().zip(&offsets) {
        central.extend(CENTRAL_SIG.to_le_bytes());
        central.extend(0x031eu16.to_le_bytes()); // version made by (Unix)
        central.extend(20u16.to_le_bytes()); // version needed
        central.extend(entry.gp.to_le_bytes());
        central.extend(entry.method.to_le_bytes());
        central.extend(0u16.to_le_bytes()); // mod time
        central.extend(0u16.to_le_bytes()); // mod date
        central.extend(entry.crc.to_le_bytes());
        central.extend(entry.csize.to_le_bytes());
        central.extend(entry.usize_.to_le_bytes());
        central.extend((entry.name.len() as u16).to_le_bytes());
        central.extend((entry.extra.len() as u16).to_le_bytes());
        central.extend((entry.comment.len() as u16).to_le_bytes());
        central.extend(0u16.to_le_bytes()); // disk start
        central.extend(0u16.to_le_bytes()); // internal attrs
        central.extend(entry.ext_attrs.to_le_bytes());
        central.extend(offset.to_le_bytes());
        central.extend(entry.name.as_bytes());
        central.extend(&entry.extra);
        central.extend(&entry.comment);
    }
    let cd_size = central.len() as u32;

    let mut out = local;
    out.extend(central);
    out.extend(EOCD_SIG.to_le_bytes());
    out.extend(0u16.to_le_bytes()); // disk number
    out.extend(0u16.to_le_bytes()); // cd start disk
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend(cd_size.to_le_bytes());
    out.extend(cd_offset.to_le_bytes());
    out.extend(0u16.to_le_bytes()); // comment length
    out
}

/// A benign package staged through the real `cabin package` code
/// path, so the verifier is pinned to what publish actually emits.
/// Exercises rich dependency shapes (optional, cfg-conditioned,
/// `default-features = false`, a `"1.2"`-style requirement that
/// normalizes), a library target with an interface standard (a
/// non-empty derived `standards` table), and declared features.
fn benign(dir: &TempDir) -> (PathBuf, PendingVersion) {
    let staged = benign_staged(dir);
    write_pending(dir, &staged.archive_bytes, &staged)
}

fn benign_staged(dir: &TempDir) -> cabin_package::StagedPackage {
    dir.child("pkg/cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "1.2.3"
license = "MIT OR Apache-2.0"
cxx-standard = "c++20"

[dependencies]
fmt = "1.2"
ssl = { version = "^3", optional = true, default-features = false }

[target.'cfg(os = "windows")'.dependencies]
winonly = "^1"

[dev-dependencies]
catch2 = { version = "^3", features = ["main"] }

[features]
default = []
tls = ["dep:ssl"]

[target.demo]
type = "library"
sources = ["src/lib.cc"]
interface-cxx-standard = "c++17"
links = "demo-native"
"#,
        )
        .unwrap();
    dir.child("pkg/src/lib.cc").write_str("int f();\n").unwrap();
    cabin_package::stage_with_project(
        dir.child("pkg/cabin.toml").path(),
        None,
        None,
        &cabin_core::WorkspaceDependencies::new(),
    )
    .unwrap()
}

fn write_pending(
    dir: &TempDir,
    archive_bytes: &[u8],
    staged: &cabin_package::StagedPackage,
) -> (PathBuf, PendingVersion) {
    let archive = dir.child("archive.zip");
    archive.write_binary(archive_bytes).unwrap();
    let hex = staged.checksum.hex().to_owned();
    let pending = PendingVersion {
        name: staged.name.as_str().to_owned(),
        version: staged.version.to_string(),
        revision: revision_of(&hex),
        checksum: staged.checksum.clone(),
        published_at: "2026-07-10T00:00:00.000Z".to_owned(),
        metadata: serde_json::to_value(&staged.metadata).unwrap(),
    };
    (archive.to_path_buf(), pending)
}

/// Wrap hostile archive bytes in a listing entry whose checksum
/// matches, exactly like a malicious publish that passed the server's
/// synchronous checks (correct framing and checksum).  The metadata is
/// the generic `demo@1.2.3` document; hostile archives that reject at
/// the structure pass never reach the consistency check that would use
/// it.
fn hostile_pending(dir: &TempDir, bytes: &[u8]) -> (PathBuf, PendingVersion) {
    let archive = dir.child("hostile.zip");
    archive.write_binary(bytes).unwrap();
    let hex = cabin_core::hash::hash_reader(bytes).unwrap();
    let revision = revision_of(&hex);
    let pending = PendingVersion {
        name: "demo".to_owned(),
        version: "1.2.3".to_owned(),
        revision: revision.clone(),
        checksum: cabin_core::Checksum::parse(&format!("sha256:{hex}")).unwrap(),
        published_at: "2026-07-10T00:00:00.000Z".to_owned(),
        metadata: serde_json::json!({
            "schema": 1,
            "name": "demo",
            "version": "1.2.3",
            "dependencies": {},
            "yanked": false,
            "checksum": format!("sha256:{hex}"),
            "source": {
                "type": "archive",
                "path": format!("../archives/demo/demo-1.2.3-{revision}.zip"),
                "format": "zip",
            },
        }),
    };
    (archive.to_path_buf(), pending)
}

/// Assemble a benign container by hand and derive its listing entry
/// through the same canonical-metadata seam publish uses, so a
/// hand-built archive can reach - and pass - the consistency check.
/// Used for shapes the real packager cannot emit but that must still
/// verify (a huge flat tree, a UTF-8-flagged non-ASCII name).
fn hand_pending(dir: &TempDir, entries: &[Entry], manifest: &str) -> (PathBuf, PendingVersion) {
    pending_of(dir, &assemble(entries), manifest)
}

fn pending_of(dir: &TempDir, bytes: &[u8], manifest: &str) -> (PathBuf, PendingVersion) {
    let archive = dir.child("hand.zip");
    archive.write_binary(bytes).unwrap();
    let checksum = cabin_core::Checksum::of_bytes(bytes);
    let hex = checksum.hex().to_owned();
    let parsed = cabin_manifest::parse_manifest_str(manifest).unwrap();
    let package = parsed.package.unwrap();
    let metadata = cabin_package::metadata::canonical_metadata(&package, &checksum, None);
    let pending = PendingVersion {
        name: package.name.as_str().to_owned(),
        version: package.version.to_string(),
        revision: revision_of(&hex),
        checksum,
        published_at: "2026-07-10T00:00:00.000Z".to_owned(),
        metadata: serde_json::to_value(metadata).unwrap(),
    };
    (archive.to_path_buf(), pending)
}

/// The revision id the registry records beside a checksum: its
/// leading 16 hex characters.  Deliberately not
/// `Checksum::revision_id`, the method `inspect` checks against, so a
/// regression there cannot hide behind a matching fixture.
fn revision_of(checksum_hex: &str) -> String {
    checksum_hex[..16].to_owned()
}

fn assert_rejected(archive: &std::path::Path, pending: &PendingVersion, reason: Reason) {
    let verdict = inspect(archive, pending, &Limits::default(), None).unwrap();
    assert_eq!(verdict, Verdict::Rejected(vec![reason]));
}

fn hostile_one(dir: &TempDir, entry: Entry) -> (PathBuf, PendingVersion) {
    hostile_pending(dir, &assemble(&[entry]))
}

const MINIMAL_MANIFEST: &str = r#"[package]
name = "demo"
version = "1.2.3"
"#;

// ---------------------------------------------------------------------------
// Benign round-trips through the real packager.
// ---------------------------------------------------------------------------

#[test]
fn benign_archive_verifies() {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = benign(&dir);
    let verdict = inspect(&archive, &pending, &Limits::default(), None).unwrap();
    assert_eq!(verdict, Verdict::Verified);
}

/// A member's archive holds its own values in place of every
/// `workspace = true`, so the verifier, which sees no workspace, reads
/// the metadata the member was staged with.
#[test]
fn an_archive_of_a_workspace_member_verifies() {
    let manifest = |package: &str, fmt: &str, ssl: &str, winonly: &str, catch2: &str| {
        format!(
            r#"[package]
name = "demo"
version = "1.2.3"
license = "MIT OR Apache-2.0"
repository = "https://Example.org"
{package}

[dependencies]
fmt = {fmt}
ssl = {ssl}

[target.'cfg(os = "windows")'.dependencies]
winonly = {winonly}

[dev-dependencies]
catch2 = {catch2}

[features]
tls = ["dep:ssl"]

[target.demo]
type = "library"
sources = ["src/lib.c", "src/lib.cc"]
"#
        )
    };
    let marker = "{ workspace = true }";
    let member = manifest(
        r"c-standard.workspace = true
cxx-standard.workspace = true
interface-c-standard.workspace = true
interface-cxx-standard.workspace = true",
        marker,
        r#"{ workspace = true, optional = true, features = ["alpn"] }"#,
        marker,
        marker,
    );
    // What the workspace loader makes of the member.
    let resolved = manifest(
        r#"c-standard = "c11"
cxx-standard = "c++20"
interface-c-standard = "c99"
interface-cxx-standard = { min = "c++17", max = "c++23" }"#,
        r#""1.2""#,
        r#"{ version = "^3", optional = true, default-features = false, features = ["tls13", "alpn"] }"#,
        r#""^1""#,
        r#"{ version = "^3", features = ["main"] }"#,
    );
    let shared = cabin_manifest::parse_manifest_str(
        r#"[workspace.dependencies]
fmt = "1.2"
ssl = { version = "^3", default-features = false, features = ["tls13"] }
catch2 = { version = "^3", features = ["main"] }
winonly = "^1"
"#,
    );
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(&member).unwrap();
    dir.child("src/lib.c").write_str("int f;\n").unwrap();
    dir.child("src/lib.cc").write_str("int g;\n").unwrap();
    let staged = cabin_package::stage_with_project(
        dir.child("cabin.toml").path(),
        cabin_manifest::parse_manifest_str(&resolved)
            .unwrap()
            .package,
        None,
        &shared.unwrap().workspace.unwrap().dependencies,
    )
    .unwrap();
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    let verdict = inspect(&archive, &pending, &Limits::default(), None).unwrap();
    assert_eq!(verdict, Verdict::Verified);
}

/// A stored `links` table that disagrees with the one re-derived
/// from the archived manifest - value, extra key, or absence - is a
/// metadata mismatch: identities the index advertises must be
/// exactly the identities the archive declares.
#[test]
fn tampered_links_metadata_rejects() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.metadata["links"] = serde_json::json!({ "demo": "z" });
    assert_rejected(&archive, &pending, Reason::MetadataMismatch);

    let (archive, mut pending) = benign(&dir);
    pending.metadata["links"] = serde_json::json!({ "demo": "demo-native", "ghost": "z" });
    assert_rejected(&archive, &pending, Reason::MetadataMismatch);

    let (archive, mut pending) = benign(&dir);
    pending
        .metadata
        .as_object_mut()
        .unwrap()
        .remove("links")
        .expect("the benign package declares links");
    assert_rejected(&archive, &pending, Reason::MetadataMismatch);
}

/// The registry stores a published `license` without interpreting it,
/// so this pass is what holds the served value to the archived
/// manifest's SPDX-validated declaration: another expression, an
/// explicit `null`, or an absent field is a metadata mismatch.
#[test]
fn tampered_license_metadata_rejects() {
    let dir = TempDir::new().unwrap();
    for tampered in [
        Some(serde_json::json!("MIT")),
        Some(serde_json::Value::Null),
        None,
    ] {
        let (archive, mut pending) = benign(&dir);
        assert_eq!(pending.metadata["license"], "MIT OR Apache-2.0");
        let fields = pending.metadata.as_object_mut().unwrap();
        match tampered {
            Some(value) => fields.insert("license".to_owned(), value),
            None => fields.remove("license"),
        };
        assert_rejected(&archive, &pending, Reason::MetadataMismatch);
    }
}

/// The stored `build-script` is the build script the archive holds in
/// its root, by name: one the archive lacks, another name, an explicit
/// `null`, or an archive's script left undeclared is a metadata
/// mismatch.
#[test]
fn a_declared_build_script_is_the_archives() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.metadata["build-script"] = "build.c".into();
    assert_rejected(&archive, &pending, Reason::MetadataMismatch);

    dir.child("pkg/build.c")
        .write_str("int main(void) { return 0; }\n")
        .unwrap();
    for tampered in [
        Some(serde_json::json!("build.cpp")),
        Some(serde_json::Value::Null),
        None,
    ] {
        let (archive, mut pending) = benign(&dir);
        assert_eq!(pending.metadata["build-script"], "build.c");
        assert_eq!(
            inspect(&archive, &pending, &Limits::default(), None).unwrap(),
            Verdict::Verified
        );
        let fields = pending.metadata.as_object_mut().unwrap();
        match tampered {
            Some(value) => fields.insert("build-script".to_owned(), value),
            None => fields.remove("build-script"),
        };
        assert_rejected(&archive, &pending, Reason::MetadataMismatch);
    }
}

/// A hosted package is always scoped: the full `<scope>/<name>` string
/// threads identically through the archive manifest, the canonical
/// metadata document, and the admin listing row, and the three-way
/// consistency check verifies it.
#[test]
fn scoped_archive_verifies() {
    let dir = TempDir::new().unwrap();
    dir.child("pkg/cabin.toml")
        .write_str(
            r#"[package]
name = "acme/demo"
version = "1.2.3"
cxx-standard = "c++20"

[target.demo]
type = "library"
sources = ["src/lib.cc"]
"#,
        )
        .unwrap();
    dir.child("pkg/src/lib.cc").write_str("int f();\n").unwrap();
    let staged = cabin_package::stage_with_project(
        dir.child("pkg/cabin.toml").path(),
        None,
        None,
        &cabin_core::WorkspaceDependencies::new(),
    )
    .unwrap();
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    assert_eq!(pending.name, "acme/demo");
    let verdict = inspect(&archive, &pending, &Limits::default(), None).unwrap();
    assert_eq!(verdict, Verdict::Verified);

    // A listing row naming a different scope must not bind this
    // archive's verdict.
    let mut mismatched = pending;
    mismatched.name = "intruder/demo".to_owned();
    assert_rejected(&archive, &mismatched, Reason::NameMismatch);
}

#[test]
fn long_paths_within_the_cap_verify() {
    // A 127-byte path is well under the 256-byte default cap; the real
    // packager emits it as an ordinary long name field and the
    // verifier must tolerate it.
    let dir = TempDir::new().unwrap();
    let long = format!("src/{}.cc", "a".repeat(120));
    dir.child("pkg/cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "1.2.3"
"#,
        )
        .unwrap();
    dir.child(format!("pkg/{long}"))
        .write_str("int f();\n")
        .unwrap();
    let staged = cabin_package::stage_with_project(
        dir.child("pkg/cabin.toml").path(),
        None,
        None,
        &cabin_core::WorkspaceDependencies::new(),
    )
    .unwrap();
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    let verdict = inspect(&archive, &pending, &Limits::default(), None).unwrap();
    assert_eq!(verdict, Verdict::Verified);
}

#[test]
fn source_with_an_internal_parent_component_verifies() {
    // `cabin package` accepts a within-root source that spells an
    // internal `..` and archives the resolved file; the verifier must
    // normalize the same way, not reject it as missing.
    let dir = TempDir::new().unwrap();
    dir.child("pkg/cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[target.demo]
type = "library"
sources = ["src/../lib.cc"]
"#,
        )
        .unwrap();
    dir.child("pkg/lib.cc").write_str("int f();\n").unwrap();
    let staged = cabin_package::stage_with_project(
        dir.child("pkg/cabin.toml").path(),
        None,
        None,
        &cabin_core::WorkspaceDependencies::new(),
    )
    .unwrap();
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    let verdict = inspect(&archive, &pending, &Limits::default(), None).unwrap();
    assert_eq!(verdict, Verdict::Verified);
}

/// A non-ASCII entry name is legal only with the UTF-8 general-purpose
/// bit (bit 11) set; a hand-built archive that sets it exactly must
/// verify.  The negative direction is
/// `utf8_bit_set_on_ascii_name_is_rejected` /
/// `non_ascii_name_without_utf8_bit_is_rejected`.
#[test]
fn non_ascii_name_with_the_utf8_bit_verifies() {
    let dir = TempDir::new().unwrap();
    let entries = [
        Entry::deflated("cabin.toml", MINIMAL_MANIFEST.as_bytes()),
        Entry::deflated("src/café.h", b"int f();\n"),
    ];
    let (archive, pending) = hand_pending(&dir, &entries, MINIMAL_MANIFEST);
    let verdict = inspect(&archive, &pending, &Limits::default(), None).unwrap();
    assert_eq!(verdict, Verdict::Verified);
}

#[test]
fn small_compressible_archive_stays_within_the_ratio_floor() {
    // A repeated generated-table line deflates hundreds of times over,
    // so this 1.5 MiB source ships in a few KiB - far past the ratio
    // cap; only the floor keeps the archive verifiable.
    let dir = TempDir::new().unwrap();
    let table = b"0, 0, 0, 0, 0, 0, 0, 0,\n".repeat(1 << 16);
    let entries = [
        Entry::deflated("cabin.toml", MINIMAL_MANIFEST.as_bytes()),
        Entry::deflated("src/table.h", &table),
    ];
    let (archive, pending) = hand_pending(&dir, &entries, MINIMAL_MANIFEST);
    let verdict = inspect(&archive, &pending, &Limits::default(), None).unwrap();
    assert_eq!(verdict, Verdict::Verified);
}

#[test]
fn decompressed_budget_uses_permitted_entries_and_the_whole_archive() {
    let dir = TempDir::new().unwrap();
    // Two entries fill the floor for three permitted entries exactly.
    let total = 4 * 1024 * 1024 + 3 * 2048;
    let table = vec![b' '; total - MINIMAL_MANIFEST.len()];
    let entries = [
        Entry::deflated("cabin.toml", MINIMAL_MANIFEST.as_bytes()),
        Entry::deflated("src/table.h", &table),
    ];
    let (archive, pending) = hand_pending(&dir, &entries, MINIMAL_MANIFEST);
    let mut limits = Limits {
        ratio_cap: 1,
        max_entries: 3,
        ..Limits::default()
    };
    let check = |limits: &Limits| inspect(&archive, &pending, limits, None).unwrap();
    let over = Verdict::Rejected(vec![Reason::DecompressedTooLarge]);
    assert_eq!(check(&limits), Verdict::Verified);
    limits.max_entries = 2;
    assert_eq!(check(&limits), over);

    // Now only the ratio can admit the same archive, including its zip framing.
    let compressed = fs::metadata(&archive).unwrap().len();
    limits.ratio_cap = (total as u64).div_ceil(compressed);
    assert_eq!(check(&limits), Verdict::Verified);
    limits.ratio_cap -= 1;
    assert_eq!(check(&limits), over);
}

/// The profile permits the store method (0) as well as deflate; the
/// real packager only emits deflate, so a hand-built stored entry is
/// the only exercise of that decode branch and its CRC check.
#[test]
fn stored_entry_verifies() {
    let dir = TempDir::new().unwrap();
    let entries = [Entry::stored("cabin.toml", MINIMAL_MANIFEST.as_bytes())];
    let (archive, pending) = hand_pending(&dir, &entries, MINIMAL_MANIFEST);
    let verdict = inspect(&archive, &pending, &Limits::default(), None).unwrap();
    assert_eq!(verdict, Verdict::Verified);
}

// ---------------------------------------------------------------------------
// The client extracts what verifies: `docs/remote-registry.md`, "Server checks
// versus client extraction".  `scan/client.rs` proves it, given how the zip
// parser and the decoder read an archive; these tests check that on the largest
// and the oddest archives that verify.
// ---------------------------------------------------------------------------

/// `bytes`, an archive of `files`, verifies, and the client extracts exactly
/// these files from it.
fn assert_client_extracts(bytes: &[u8], files: &[(String, Vec<u8>)]) {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = pending_of(&dir, bytes, MINIMAL_MANIFEST);
    let verdict = inspect(&archive, &pending, &Limits::default(), None).unwrap();
    assert_eq!(verdict, Verdict::Verified);

    let out = dir.child("out");
    let options = cabin_artifact::SafeExtractOptions::default();
    cabin_artifact::safe_extract_zip(&archive, out.path(), options).unwrap();
    for (name, contents) in files {
        assert!(
            fs::read(out.child(name).path()).unwrap() == *contents,
            "{name}"
        );
    }
    assert_eq!(count_files(out.path()), files.len());
}

fn count_files(dir: &std::path::Path) -> usize {
    let entries = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap());
    entries
        .map(|entry| {
            if entry.file_type().unwrap().is_dir() {
                count_files(&entry.path())
            } else {
                1
            }
        })
        .sum()
}

#[test]
fn the_client_extracts_entries_of_every_kind_that_verifies() {
    let mut files = vec![(
        "cabin.toml".to_owned(),
        MINIMAL_MANIFEST.as_bytes().to_vec(),
    )];
    let mut entries = vec![Entry::deflated("cabin.toml", MINIMAL_MANIFEST.as_bytes())];
    // No type or a regular file, with other permission and DOS bits.
    let attributes = [
        0,
        0x21,
        0o644 << 16,
        0o100_644 << 16,
        0o104_755 << 16 | 0x20,
        0o107_777 << 16 | 0xffef,
    ];
    for (i, attributes) in attributes.into_iter().enumerate() {
        for (name, contents) in [("empty", &b""[..]), ("sub/ü", b"text\n")] {
            let name = format!("{i}/{name}");
            for mut entry in [
                Entry::stored(&format!("{name}.s"), contents),
                Entry::deflated(&format!("{name}.d"), contents),
            ] {
                entry.ext_attrs = attributes;
                files.push((entry.name.clone(), contents.to_vec()));
                entries.push(entry);
            }
        }
    }
    // Directories whose names differ only in case.
    for name in ["Case/x", "case/y"] {
        files.push((name.to_owned(), b"text\n".to_vec()));
        entries.push(Entry::stored(name, b"text\n"));
    }
    // The system that made an entry decides how a reader takes its attributes:
    // DOS, Unix, NTFS, VFAT, macOS, and one that nobody has assigned.
    let made_by_unix = [&CENTRAL_SIG.to_le_bytes()[..], &[0x1e, 3]].concat();
    for system in [0, 3, 10, 14, 19, 255] {
        let mut bytes = assemble(&entries);
        let records: Vec<usize> = (0..bytes.len())
            .filter(|&at| bytes[at..].starts_with(&made_by_unix))
            .collect();
        assert_eq!(records.len(), entries.len());
        for at in records {
            bytes[at + 5] = system;
        }
        assert_client_extracts(&bytes, &files);
    }
}

#[test]
fn the_client_extracts_a_manifest_alone() {
    let entries = [Entry::stored("cabin.toml", MINIMAL_MANIFEST.as_bytes())];
    let files = [(
        "cabin.toml".to_owned(),
        MINIMAL_MANIFEST.as_bytes().to_vec(),
    )];
    assert_client_extracts(&assemble(&entries), &files);
}

#[test]
fn the_client_extracts_a_small_archive_that_fills_the_ratio_floor() {
    // The floor of the ratio cap, from an archive of a few KiB.
    let most = 4 * 1024 * 1024 + 10_000 * 2048;
    let table = vec![b' '; most - MINIMAL_MANIFEST.len()];
    let files = [
        (
            "cabin.toml".to_owned(),
            MINIMAL_MANIFEST.as_bytes().to_vec(),
        ),
        ("table.h".to_owned(), table),
    ];
    let entries: Vec<Entry> = files
        .iter()
        .map(|(name, contents)| Entry::deflated(name, contents))
        .collect();
    assert_client_extracts(&assemble(&entries), &files);
}

#[test]
// Windows limits a whole path to about as many characters.
#[cfg(not(windows))]
fn the_client_extracts_the_most_and_longest_names_that_verify() {
    // Each of 9,999 files has a directory of its own.
    let mut files = vec![(
        "cabin.toml".to_owned(),
        MINIMAL_MANIFEST.as_bytes().to_vec(),
    )];
    files.extend((1..10_000).map(|i| (format!("{i:0>127}/{}", "f".repeat(128)), Vec::new())));
    let entries: Vec<Entry> = files
        .iter()
        .map(|(name, contents)| Entry::stored(name, contents))
        .collect();
    assert_client_extracts(&assemble(&entries), &files);
}

// ---------------------------------------------------------------------------
// Path rules.
// ---------------------------------------------------------------------------

#[test]
fn path_traversal_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = hostile_one(&dir, Entry::deflated("../evil", b"x"));
    assert_rejected(&archive, &pending, Reason::PathTraversal);
}

#[test]
fn absolute_path_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = hostile_one(&dir, Entry::deflated("/etc/passwd", b"x"));
    assert_rejected(&archive, &pending, Reason::AbsolutePath);
}

#[test]
fn windows_drive_path_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = hostile_one(&dir, Entry::deflated("c:/evil", b"x"));
    assert_rejected(&archive, &pending, Reason::AbsolutePath);
}

#[test]
fn backslash_name_is_invalid() {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = hostile_one(&dir, Entry::deflated("a\\b", b"x"));
    assert_rejected(&archive, &pending, Reason::InvalidPath(None));
}

#[test]
fn dot_component_is_invalid() {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = hostile_one(&dir, Entry::deflated("a/./b", b"x"));
    assert_rejected(&archive, &pending, Reason::InvalidPath(None));
}

#[test]
fn trailing_slash_directory_marker_is_invalid() {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = hostile_one(&dir, Entry::deflated("src/", b""));
    assert_rejected(&archive, &pending, Reason::InvalidPath(None));
}

/// A Windows-hostile component surfaces the shared portability rule it
/// violated as the parenthesized detail.
#[test]
fn portability_violation_carries_its_detail() {
    for (name, detail) in [
        ("src/a:b.h", "colon"),
        ("CON", "windows device name"),
        ("file.", "trailing dot"),
    ] {
        let dir = TempDir::new().unwrap();
        let (archive, pending) = hostile_one(&dir, Entry::deflated(name, b"x"));
        assert_rejected(&archive, &pending, Reason::InvalidPath(Some(detail)));
    }
}

#[test]
fn over_long_path_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = hostile_one(&dir, Entry::deflated(&"a".repeat(64), b"x"));
    let limits = Limits {
        max_path_len: 32,
        ..Limits::default()
    };
    let verdict = inspect(&archive, &pending, &limits, None).unwrap();
    assert_eq!(verdict, Verdict::Rejected(vec![Reason::PathTooLong]));
}

// ---------------------------------------------------------------------------
// Entry types.
// ---------------------------------------------------------------------------

#[test]
fn symlink_type_is_rejected() {
    // S_IFLNK in the external attributes' high bits.
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("link", b"cabin.toml");
    entry.ext_attrs = 0o120_777 << 16;
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::ForbiddenEntryType);
}

#[test]
fn dos_directory_attribute_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("adir", b"");
    entry.ext_attrs = 0x10;
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::ForbiddenEntryType);
}

// ---------------------------------------------------------------------------
// Collisions.
// ---------------------------------------------------------------------------

#[test]
fn duplicate_paths_are_rejected() {
    let dir = TempDir::new().unwrap();
    let bytes = assemble(&[
        Entry::deflated("src/a.cc", b"first"),
        Entry::deflated("src/a.cc", b"second"),
    ]);
    let (archive, pending) = hostile_pending(&dir, &bytes);
    assert_rejected(&archive, &pending, Reason::DuplicatePath);
}

#[test]
fn case_folded_duplicate_names_are_rejected() {
    let dir = TempDir::new().unwrap();
    let bytes = assemble(&[
        Entry::deflated("README", b"a"),
        Entry::deflated("readme", b"b"),
    ]);
    let (archive, pending) = hostile_pending(&dir, &bytes);
    assert_rejected(&archive, &pending, Reason::CaseConflict);
}

#[test]
fn normalization_aliased_names_are_rejected() {
    let dir = TempDir::new().unwrap();
    let bytes = assemble(&[
        Entry::deflated("\u{c5}.h", b"a"),
        Entry::deflated("A\u{30a}.h", b"b"),
    ]);
    let (archive, pending) = hostile_pending(&dir, &bytes);
    assert_rejected(&archive, &pending, Reason::CaseConflict);
}

#[test]
fn file_used_as_directory_is_rejected() {
    // A regular file `src` alongside `src/main.cc` cannot be extracted;
    // both orderings reject the same way.
    for entries in [
        vec![
            Entry::deflated("src", b"i am a file"),
            Entry::deflated("src/main.cc", b"int main(){}"),
        ],
        vec![
            Entry::deflated("src/main.cc", b"int main(){}"),
            Entry::deflated("src", b"i am a file"),
        ],
    ] {
        let dir = TempDir::new().unwrap();
        let (archive, pending) = hostile_pending(&dir, &assemble(&entries));
        assert_rejected(&archive, &pending, Reason::PathConflict);
    }
}

#[test]
fn case_folded_file_used_as_directory_is_rejected() {
    // `a` (a file) versus `A/b` collides only under case folding.
    let dir = TempDir::new().unwrap();
    let bytes = assemble(&[Entry::deflated("a", b"x"), Entry::deflated("A/b", b"y")]);
    let (archive, pending) = hostile_pending(&dir, &bytes);
    assert_rejected(&archive, &pending, Reason::CaseConflict);
}

// ---------------------------------------------------------------------------
// Size discipline.
// ---------------------------------------------------------------------------

#[test]
fn entry_flood_is_rejected() {
    let dir = TempDir::new().unwrap();
    let entries: Vec<Entry> = (0..8)
        .map(|i| Entry::deflated(&format!("f{i}"), b"x"))
        .collect();
    let (archive, pending) = hostile_pending(&dir, &assemble(&entries));
    let limits = Limits {
        max_entries: 4,
        ..Limits::default()
    };
    let verdict = inspect(&archive, &pending, &limits, None).unwrap();
    assert_eq!(verdict, Verdict::Rejected(vec![Reason::TooManyEntries]));
}

#[test]
fn directory_flood_is_rejected() {
    // Two entries, five directories.
    let dir = TempDir::new().unwrap();
    let entries = [
        Entry::deflated("a/b/c/f", b"x"),
        Entry::deflated("d/e/f", b"x"),
    ];
    let (archive, pending) = hostile_pending(&dir, &assemble(&entries));
    let limits = Limits {
        max_entries: 4,
        ..Limits::default()
    };
    let verdict = inspect(&archive, &pending, &limits, None).unwrap();
    assert_eq!(verdict, Verdict::Rejected(vec![Reason::TooManyEntries]));
}

#[test]
fn decompression_bomb_is_rejected() {
    // A tiny deflate body that declares a 64 MiB uncompressed size,
    // well over the ratio floor (~24 MiB for the default entry cap):
    // the cheap pre-check on the declared sum aborts before anything
    // is inflated.
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("cabin.toml", b"x");
    entry.usize_ = 64 * 1024 * 1024;
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::DecompressedTooLarge);
}

#[test]
fn absolute_cap_bounds_low_ratio_archives() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("cabin.toml", b"x");
    entry.usize_ = 64 * 1024;
    let (archive, pending) = hostile_one(&dir, entry);
    let limits = Limits {
        abs_cap_bytes: 1024,
        ..Limits::default()
    };
    let verdict = inspect(&archive, &pending, &limits, None).unwrap();
    assert_eq!(
        verdict,
        Verdict::Rejected(vec![Reason::DecompressedTooLarge])
    );
}

// ---------------------------------------------------------------------------
// Banned zip features.
// ---------------------------------------------------------------------------

#[test]
fn unsupported_compression_method_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("cabin.toml", b"x");
    entry.method = 99;
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::UnsupportedZipFeature("method"));
}

#[test]
fn data_descriptor_flag_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("cabin.toml", b"x");
    entry.gp |= 0x0008;
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(
        &archive,
        &pending,
        Reason::UnsupportedZipFeature("data descriptor"),
    );
}

#[test]
fn utf8_bit_set_on_ascii_name_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("cabin.toml", b"x");
    entry.gp = 0x0800;
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::UnsupportedZipFeature("gp flag"));
}

#[test]
fn name_that_is_not_utf8_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut bytes = assemble(&[Entry::deflated("é.h", b"x")]);
    while let Some(at) = bytes.windows(4).position(|name| name == "é.h".as_bytes()) {
        bytes[at + 1] = 0xFF;
    }
    let (archive, pending) = hostile_pending(&dir, &bytes);
    assert_rejected(&archive, &pending, Reason::InvalidPath(None));
}

#[test]
fn non_ascii_name_without_utf8_bit_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("café.h", b"x");
    entry.gp = 0;
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::UnsupportedZipFeature("gp flag"));
}

#[test]
fn extra_field_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("cabin.toml", b"x");
    entry.extra = vec![0u8; 4];
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(
        &archive,
        &pending,
        Reason::UnsupportedZipFeature("extra field"),
    );
}

#[test]
fn entry_comment_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("cabin.toml", b"x");
    entry.comment = b"hi".to_vec();
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::UnsupportedZipFeature("comment"));
}

#[test]
fn zip64_sentinel_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("cabin.toml", b"x");
    entry.usize_ = 0xFFFF_FFFF;
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::UnsupportedZipFeature("zip64"));
}

#[test]
fn eocd_zip64_total_sentinel_is_rejected() {
    // A `0xFFFF` total-entries field in the EOCD is the zip64 marker; it
    // is reported distinctly (`unsupported_zip_feature (zip64)`), not
    // lumped into the generic `archive_invalid` for a count mismatch.
    let dir = TempDir::new().unwrap();
    let mut bytes = assemble(&[Entry::deflated("cabin.toml", b"x")]);
    let n = bytes.len();
    // EOCD total-entries field: `len - 22 + 10`.
    bytes[n - 12..n - 10].copy_from_slice(&0xFFFFu16.to_le_bytes());
    let (archive, pending) = hostile_pending(&dir, &bytes);
    assert_rejected(&archive, &pending, Reason::UnsupportedZipFeature("zip64"));
}

/// The internal and external attributes of a last entry with a name of ten
/// bytes are where a zip64 locator would begin.
#[test]
fn a_last_record_that_looks_like_a_zip64_locator_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut bytes = assemble(&[Entry::deflated("cabin.toml", b"x")]);
    let n = bytes.len();
    bytes[n - 42..n - 38].copy_from_slice(b"PK\x06\x07");
    let (archive, pending) = hostile_pending(&dir, &bytes);
    assert_rejected(&archive, &pending, Reason::ArchiveInvalid);
}

// ---------------------------------------------------------------------------
// Header integrity.
// ---------------------------------------------------------------------------

#[test]
fn stored_entry_with_size_disagreement_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::stored("cabin.toml", b"hello");
    entry.usize_ = 6; // differs from the stored (compressed) size
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::HeaderMismatch("size"));
}

#[test]
fn crc_disagreement_is_rejected() {
    for mut entry in [
        Entry::deflated("cabin.toml", b"hello"),
        Entry::stored("cabin.toml", b"hello"),
    ] {
        let dir = TempDir::new().unwrap();
        entry.crc = 0xDEAD_BEEF;
        let (archive, pending) = hostile_one(&dir, entry);
        assert_rejected(&archive, &pending, Reason::HeaderMismatch("crc"));
    }
}

#[test]
fn corrupt_deflate_stream_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("cabin.toml", b"hello");
    entry.body = vec![0x07]; // a block of the reserved type
    entry.csize = 1;
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::HeaderMismatch("deflate"));
}

#[test]
fn bytes_after_the_deflate_stream_are_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("cabin.toml", b"hello");
    entry.body.push(0);
    entry.csize += 1;
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::HeaderMismatch("deflate"));
}

#[test]
fn local_header_disagreeing_with_central_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("cabin.toml", b"hello");
    entry.local_crc = Some(entry.crc ^ 0xFFFF_FFFF);
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::HeaderMismatch("local header"));
}

#[test]
fn truncated_deflate_stream_is_rejected() {
    let dir = TempDir::new().unwrap();
    let mut entry = Entry::deflated("cabin.toml", b"hello world, a longer payload");
    entry.body.truncate(entry.body.len() / 2);
    entry.csize = entry.body.len() as u32;
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::HeaderMismatch("deflate"));
}

#[test]
fn non_final_deflate_block_at_eof_is_rejected() {
    // A single non-final stored deflate block (BFINAL = 0) that produces
    // exactly the declared bytes with a matching CRC. `flate2`'s reader
    // maps the input EOF that follows a non-final block to a silent
    // `Ok(0)`, so only requiring `Status::StreamEnd` keeps this
    // never-terminated stream from verifying.
    let dir = TempDir::new().unwrap();
    let data = b"hello";
    let mut body = vec![0x00]; // BFINAL = 0, BTYPE = 00 (stored), byte-aligned
    body.extend((data.len() as u16).to_le_bytes());
    body.extend((!(data.len() as u16)).to_le_bytes());
    body.extend_from_slice(data);
    let mut entry = Entry::deflated("cabin.toml", data);
    entry.body = body;
    entry.csize = entry.body.len() as u32; // CRC and usize already match `data`
    let (archive, pending) = hostile_one(&dir, entry);
    assert_rejected(&archive, &pending, Reason::HeaderMismatch("deflate"));
}

// ---------------------------------------------------------------------------
// Container framing.
// ---------------------------------------------------------------------------

#[test]
fn non_archive_bytes_are_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = hostile_pending(&dir, b"this is not a zip container");
    assert_rejected(&archive, &pending, Reason::ArchiveInvalid);
}

#[test]
fn truncated_container_is_rejected() {
    let dir = TempDir::new().unwrap();
    let bytes = assemble(&[Entry::deflated("cabin.toml", b"x")]);
    let (archive, pending) = hostile_pending(&dir, &bytes[..bytes.len() / 2]);
    assert_rejected(&archive, &pending, Reason::ArchiveInvalid);
}

#[test]
fn trailing_bytes_after_the_eocd_are_rejected() {
    // The EOCD must sit at exactly `len - 22`; appended bytes break the
    // tiling equation.
    let dir = TempDir::new().unwrap();
    let mut bytes = assemble(&[Entry::deflated("cabin.toml", b"x")]);
    bytes.extend_from_slice(b"trailing");
    let (archive, pending) = hostile_pending(&dir, &bytes);
    assert_rejected(&archive, &pending, Reason::ArchiveInvalid);
}

// ---------------------------------------------------------------------------
// Consistency pass (reached only once the container is well-formed).
// ---------------------------------------------------------------------------

#[test]
fn package_display_must_match_the_manifest_and_archive() {
    let dir = TempDir::new().unwrap();
    let manifest = r#"[package]
name = "demo"
version = "1.2.3"
description = "A C library"
license = "LicenseRef-Local"
license-file = "legal/LICENSE"
readme = "README"
"#;
    let entries = [
        Entry::deflated("cabin.toml", manifest.as_bytes()),
        Entry::deflated("README", b"Overview"),
        Entry::deflated("legal/LICENSE", b"Terms"),
    ];
    let (archive, mut pending) = hand_pending(&dir, &entries, manifest);
    assert_eq!(
        inspect(&archive, &pending, &Limits::default(), None).unwrap(),
        Verdict::Verified
    );
    pending.metadata["description"] = "Different text".into();
    assert_rejected(&archive, &pending, Reason::MetadataMismatch);
    let (archive, pending) = hand_pending(&dir, &entries[..2], manifest);
    assert_rejected(&archive, &pending, Reason::ManifestInvalid);
}

#[test]
fn manifest_declaring_an_absent_source_is_rejected() {
    let dir = TempDir::new().unwrap();
    let manifest = r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[target.demo]
type = "library"
sources = ["src/lib.cc"]
"#;
    let (archive, mut pending) =
        hostile_one(&dir, Entry::deflated("cabin.toml", manifest.as_bytes()));
    assert_rejected(&archive, &pending, Reason::MissingSource);
    // What the archive lacks comes before what the listing says.
    pending.name = "other".to_owned();
    assert_rejected(&archive, &pending, Reason::MissingSource);
}

/// A precompiled header is part of the target's build like a source.
#[test]
fn manifest_declaring_an_absent_precompiled_header_is_rejected() {
    let dir = TempDir::new().unwrap();
    let manifest = r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[target.demo]
type = "library"
sources = ["src/lib.cc"]
cxx-pch = "src/pch.h"
"#;
    let bytes = assemble(&[
        Entry::deflated("cabin.toml", manifest.as_bytes()),
        Entry::deflated("src/lib.cc", b"int demo() { return 0; }\n"),
    ]);
    let (archive, pending) = hostile_pending(&dir, &bytes);
    assert_rejected(&archive, &pending, Reason::MissingSource);
}

/// The verifier never evaluates a predicate: a source only another
/// platform compiles must be archived too, or that platform's
/// consumers get a verified version they cannot build.
#[test]
fn manifest_missing_a_platform_conditional_source_is_rejected() {
    let dir = TempDir::new().unwrap();
    let manifest = r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[target.demo]
type = "library"
sources = ["src/lib.cc"]

[target.'cfg(os = "windows")'.sources]
demo = ["src/win.cc"]
"#;
    let bytes = assemble(&[
        Entry::deflated("cabin.toml", manifest.as_bytes()),
        Entry::deflated("src/lib.cc", b"int demo() { return 0; }\n"),
    ]);
    let (archive, pending) = hostile_pending(&dir, &bytes);
    assert_rejected(&archive, &pending, Reason::MissingSource);
}

#[test]
fn missing_manifest_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = hostile_one(&dir, Entry::deflated("src/a.cc", b"x"));
    assert_rejected(&archive, &pending, Reason::ManifestMissing);
}

#[test]
fn unparsable_manifest_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = hostile_one(&dir, Entry::deflated("cabin.toml", b"not toml ["));
    assert_rejected(&archive, &pending, Reason::ManifestInvalid);
}

#[test]
fn unpublishable_manifests_are_rejected() {
    // The real client cannot archive these manifests
    // (`cabin_package::validate::validate_publishable`); an archive
    // carrying one was hand-crafted.
    let dir = TempDir::new().unwrap();
    for manifest in [
        // A [patch] table leaks local override state.
        r#"[package]
name = "demo"
version = "1.2.3"

[patch]
fmt = { path = "../fmt" }
"#,
        // A target source escaping the package root.
        r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++17"

[target.demo]
type = "library"
sources = ["../outside.cc"]
"#,
        // A path dependency is not publishable.
        r#"[package]
name = "demo"
version = "1.2.3"

[dependencies]
local = { path = "../local" }
"#,
        // The workspace a marker refers to is not in the archive.
        r#"[package]
name = "demo"
version = "1.2.3"

[dependencies]
fmt.workspace = true
"#,
        r#"[package]
name = "demo"
version = "1.2.3"
license.workspace = true
"#,
        r#"[package]
name = "demo"
version = "1.2.3"
c-standard.workspace = true
"#,
    ] {
        let (archive, pending) =
            hostile_one(&dir, Entry::deflated("cabin.toml", manifest.as_bytes()));
        let verdict = inspect(&archive, &pending, &Limits::default(), None).unwrap();
        assert_eq!(
            verdict,
            Verdict::Rejected(vec![Reason::ManifestInvalid]),
            "manifest: {manifest}"
        );
    }
}

#[test]
fn manifest_name_mismatch_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.name = "other".to_owned();
    pending.metadata["name"] = serde_json::json!("other");
    assert_rejected(&archive, &pending, Reason::NameMismatch);
}

#[test]
fn listing_name_mismatch_is_rejected() {
    // The row the verdict would bind to disagrees with the manifest
    // even though the metadata document agrees.
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.name = "other".to_owned();
    assert_rejected(&archive, &pending, Reason::NameMismatch);
}

#[test]
fn listing_version_or_checksum_mismatch_alone_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, pending) = benign(&dir);
    let mut other = pending.clone();
    other.version = "9.9.9".to_owned();
    assert_rejected(&archive, &other, Reason::VersionMismatch);
    // The row comes before the document.
    other.metadata["name"] = serde_json::json!("other");
    assert_rejected(&archive, &other, Reason::VersionMismatch);
    let wrong = "0".repeat(64);
    let mut other = pending;
    other.revision = revision_of(&wrong);
    other.checksum = cabin_core::Checksum::parse(&format!("sha256:{wrong}")).unwrap();
    assert_rejected(&archive, &other, Reason::ChecksumMismatch);
    other.metadata["name"] = serde_json::json!("other");
    assert_rejected(&archive, &other, Reason::ChecksumMismatch);
    // The first difference decides: name, version, checksum.
    other.version = "9.9.9".to_owned();
    assert_rejected(&archive, &other, Reason::VersionMismatch);
    other.name = "other".to_owned();
    assert_rejected(&archive, &other, Reason::NameMismatch);
}

#[test]
fn version_mismatch_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.version = "9.9.9".to_owned();
    pending.metadata["version"] = serde_json::json!("9.9.9");
    assert_rejected(&archive, &pending, Reason::VersionMismatch);
}

#[test]
fn dependency_set_mismatch_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.metadata["dependencies"] = serde_json::json!({});
    assert_rejected(&archive, &pending, Reason::DependencyMismatch);
}

#[test]
fn dependency_requirement_mismatch_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.metadata["dependencies"] = serde_json::json!({ "fmt": "^11" });
    assert_rejected(&archive, &pending, Reason::DependencyMismatch);
}

#[test]
fn dev_dependency_mismatch_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending
        .metadata
        .as_object_mut()
        .unwrap()
        .remove("dev-dependencies");
    assert_rejected(&archive, &pending, Reason::DependencyMismatch);
}

#[test]
fn build_dependency_mismatch_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.metadata["build-dependencies"] = serde_json::json!({ "acme/gen": "^1" });
    assert_rejected(&archive, &pending, Reason::DependencyMismatch);
}

#[test]
fn language_standard_mismatch_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.metadata["language"] = serde_json::json!({ "cxx_standard": "c++17" });
    assert_rejected(&archive, &pending, Reason::LanguageStandardMismatch);
}

#[test]
fn checksum_mismatch_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    // The row stays self-consistent (revision derived from the
    // checksum it carries); it just names bytes this archive is not.
    let wrong = "0".repeat(64);
    pending.revision = revision_of(&wrong);
    pending.checksum = cabin_core::Checksum::parse(&format!("sha256:{wrong}")).unwrap();
    pending.metadata["checksum"] = serde_json::json!(format!("sha256:{wrong}"));
    assert_rejected(&archive, &pending, Reason::ChecksumMismatch);
}

#[test]
fn metadata_checksum_mismatch_alone_is_rejected() {
    // Defense in depth: the listing checksum is right (the row would
    // accept the verdict binding) but the stored document disagrees
    // with the bytes.
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.metadata["checksum"] = serde_json::json!(format!("sha256:{}", "0".repeat(64)));
    assert_rejected(&archive, &pending, Reason::ChecksumMismatch);
}

#[test]
fn a_revision_contradicting_the_checksum_is_an_operational_failure() {
    // The registry derives the revision from the checksum, so a
    // listing row where they disagree is corrupt state, never a
    // publisher's fault: no verdict, the version stays pending.
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.revision = "0".repeat(16);
    let err = inspect(&archive, &pending, &Limits::default(), None).unwrap_err();
    assert_matches!(err, VerifyError::RevisionMismatch { .. });
}

#[test]
fn a_revisionless_source_path_is_rejected() {
    // The canonical `source.path` embeds the packaging revision; a
    // stored document whose filename lacks it does not match what the
    // archived manifest derives.
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.metadata["source"]["path"] = serde_json::json!("../archives/demo/demo-1.2.3.zip");
    assert_rejected(&archive, &pending, Reason::MetadataMismatch);
}

#[test]
fn a_build_metadata_version_is_rejected_as_unpublishable() {
    // The packaging axis is the revision id, so a version carrying
    // build metadata (`+cabin.N`) is not publishable and an archive
    // carrying one can never verify.
    let dir = TempDir::new().unwrap();
    let manifest = r#"[package]
name = "demo"
version = "1.2.3+cabin.1"
"#;
    let entries = [Entry::deflated("cabin.toml", manifest.as_bytes())];
    let (archive, pending) = hand_pending(&dir, &entries, manifest);
    assert_rejected(&archive, &pending, Reason::ManifestInvalid);
}

#[test]
fn unsupported_metadata_schema_is_rejected() {
    // The registry refuses schemas other than 1 at publish; if one
    // slips through anyway it must be a rejection, not an operational
    // error that would wedge the verification queue.
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.metadata["schema"] = serde_json::json!(2);
    assert_rejected(&archive, &pending, Reason::MetadataMismatch);
}

#[test]
fn feature_table_mismatch_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.metadata["features"] = serde_json::json!({
        "default": ["tls"],
        "features": { "tls": ["dep:ssl"] },
    });
    assert_rejected(&archive, &pending, Reason::MetadataMismatch);
}

#[test]
fn standards_table_mismatch_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    pending.metadata["standards"] = serde_json::json!({
        "targets": { "demo": { "interface": { "c++": { "min": "c++23" } } } },
    });
    assert_rejected(&archive, &pending, Reason::LanguageStandardMismatch);
}

#[test]
fn a_document_wrong_in_several_fields_reports_the_most_specific_reason() {
    let dir = TempDir::new().unwrap();
    let (archive, mut pending) = benign(&dir);
    for field in [
        "schema",
        "features",
        "profiles",
        "toolchain",
        "build",
        "yanked",
        "source",
        "links",
    ] {
        let mut pending = pending.clone();
        pending.metadata[field] = serde_json::json!("other");
        assert_rejected(&archive, &pending, Reason::MetadataMismatch);
    }
    // Each field is compared before those above it.
    for (field, reason) in [
        ("features", Reason::MetadataMismatch),
        ("checksum", Reason::ChecksumMismatch),
        ("upstream", Reason::UpstreamMismatch),
        ("standards", Reason::LanguageStandardMismatch),
        ("language", Reason::LanguageStandardMismatch),
        ("dev-dependencies", Reason::DependencyMismatch),
        ("build-dependencies", Reason::DependencyMismatch),
        ("dependencies", Reason::DependencyMismatch),
        ("version", Reason::VersionMismatch),
        ("name", Reason::NameMismatch),
    ] {
        pending.metadata[field] = serde_json::json!("other");
        assert_rejected(&archive, &pending, reason);
    }
}

/// `cargo registry-verify` parses the binary's stdout JSON and exit
/// codes; pin that contract.
mod binary {
    use super::*;
    use assert_cmd::Command;

    fn write_entry(dir: &TempDir, pending: &PendingVersion) -> PathBuf {
        let entry = dir.child("entry.json");
        entry
            .write_str(
                &serde_json::json!({
                    "name": pending.name,
                    "version": pending.version,
                    "revision": pending.revision,
                    "checksum": pending.checksum,
                    "published_by": 1,
                    "published_at": pending.published_at,
                    "metadata": pending.metadata,
                })
                .to_string(),
            )
            .unwrap();
        entry.to_path_buf()
    }

    fn verifier() -> Command {
        let mut cmd = Command::cargo_bin("cabin-registry-verify").unwrap();
        cmd.env_remove("VERIFY_RATIO_CAP")
            .env_remove("VERIFY_ABS_CAP_BYTES")
            .env_remove("VERIFY_MAX_ENTRIES")
            .env_remove("VERIFY_MAX_PATH_LEN");
        cmd
    }

    #[test]
    fn decoding_spends_one_budget_across_entries() {
        let dir = TempDir::new().unwrap();
        let first = Entry::deflated("a", b"123");
        let mut second = Entry::deflated("b", b"456");
        // The declared total fits both caps. With five bytes allowed,
        // decoding exceeds the budget before the size check.
        second.usize_ = 2;
        let (archive, pending) = hostile_pending(&dir, &assemble(&[first, second]));
        let entry = write_entry(&dir, &pending);
        for (cap, reason) in [
            ("5", "decompressed_too_large"),
            ("6", "header_mismatch (deflate)"),
        ] {
            verifier()
                .env("VERIFY_ABS_CAP_BYTES", cap)
                .arg(&archive)
                .arg(&entry)
                .assert()
                .success()
                .stdout(format!(
                    r#"{{"verdict":"rejected","reasons":["{reason}"]}}
"#
                ));
        }
    }

    #[test]
    fn entry_limit_includes_the_boundary_and_rejects_one_over() {
        let dir = TempDir::new().unwrap();
        let (archive, pending) = benign(&dir);
        let entry = write_entry(&dir, &pending);
        // The staged archive contains cabin.toml and src/lib.cc.
        verifier()
            .env("VERIFY_MAX_ENTRIES", "2")
            .arg(&archive)
            .arg(&entry)
            .assert()
            .success()
            .stdout("{\"verdict\":\"verified\"}\n");
        verifier()
            .env("VERIFY_MAX_ENTRIES", "1")
            .arg(&archive)
            .arg(&entry)
            .assert()
            .success()
            .stdout("{\"verdict\":\"rejected\",\"reasons\":[\"too_many_entries\"]}\n");
    }

    #[test]
    fn verified_prints_the_verdict_and_exits_zero() {
        let dir = TempDir::new().unwrap();
        let (archive, pending) = benign(&dir);
        let entry = write_entry(&dir, &pending);
        verifier()
            .arg(&archive)
            .arg(&entry)
            .assert()
            .success()
            .stdout("{\"verdict\":\"verified\"}\n");
    }

    #[test]
    fn rejected_prints_the_reason_code_and_exits_zero() {
        let dir = TempDir::new().unwrap();
        let (archive, pending) = hostile_one(&dir, Entry::deflated("../evil", b"x"));
        let entry = write_entry(&dir, &pending);
        verifier()
            .arg(&archive)
            .arg(&entry)
            .assert()
            .success()
            .stdout("{\"verdict\":\"rejected\",\"reasons\":[\"path_traversal\"]}\n");
    }

    #[test]
    fn rejected_reason_renders_its_parenthesized_detail() {
        // The reason string in the JSON is the code plus its fixed
        // detail, matching what lands in `verification_reason`.
        let dir = TempDir::new().unwrap();
        let (archive, pending) = hostile_one(&dir, Entry::deflated("src/a:b.h", b"x"));
        let entry = write_entry(&dir, &pending);
        verifier()
            .arg(&archive)
            .arg(&entry)
            .assert()
            .success()
            .stdout("{\"verdict\":\"rejected\",\"reasons\":[\"invalid_path (colon)\"]}\n");
    }

    fn operational_failure(cmd: &mut Command, diagnostic: &str) {
        cmd.assert()
            .code(2)
            .stdout("")
            .stderr(predicates::str::starts_with(format!(
                "cabin-registry-verify: {diagnostic}"
            )));
    }

    #[test]
    fn unreadable_inputs_leave_the_version_pending() {
        let dir = TempDir::new().unwrap();
        let (archive, pending) = benign(&dir);
        let entry = write_entry(&dir, &pending);
        let missing = dir.child("missing.zip");
        operational_failure(
            verifier().arg(missing.path()).arg(&entry),
            &format!("failed to read {}:", missing.display()),
        );
        let missing = dir.child("missing.json");
        operational_failure(
            verifier().arg(&archive).arg(missing.path()),
            &format!("failed to read {}:", missing.display()),
        );
    }

    #[test]
    fn malformed_listing_entries_leave_the_version_pending() {
        let dir = TempDir::new().unwrap();
        let (archive, mut pending) = benign(&dir);
        let entry = dir.child("entry.json");
        entry.write_str("{").unwrap();
        operational_failure(
            verifier().arg(&archive).arg(entry.path()),
            &format!("failed to parse {}:", entry.display()),
        );

        for value in [serde_json::Value::Null, serde_json::json!([])] {
            pending.metadata = value;
            let entry = write_entry(&dir, &pending);
            operational_failure(
                verifier().arg(&archive).arg(&entry),
                "the canonical metadata is not the shape the registry stores: missing metadata object",
            );
        }
    }

    #[test]
    fn upstream_flag_threads_the_archive_into_the_inspection() {
        let dir = TempDir::new().unwrap();
        let (upstream, hex) = default_upstream(&dir);
        let staged = provenance_staged(&dir, &hex);
        let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
        let entry = write_entry(&dir, &pending);
        verifier()
            .arg(&archive)
            .arg(&entry)
            .arg("--upstream")
            .arg(&upstream)
            .assert()
            .success()
            .stdout("{\"verdict\":\"verified\"}\n");
    }

    #[test]
    fn stray_arguments_exit_two_with_usage() {
        let dir = TempDir::new().unwrap();
        let (archive, pending) = benign(&dir);
        let entry = write_entry(&dir, &pending);
        operational_failure(
            verifier().arg(&archive).arg(&entry).arg("stray"),
            "usage: cabin-registry-verify ",
        );
    }

    #[test]
    fn invalid_limit_values_exit_two() {
        let dir = TempDir::new().unwrap();
        let (archive, pending) = benign(&dir);
        let entry = write_entry(&dir, &pending);
        operational_failure(
            verifier()
                .env("VERIFY_RATIO_CAP", "banana")
                .arg(&archive)
                .arg(&entry),
            "invalid VERIFY_RATIO_CAP value ",
        );
    }
}

// ---- Upstream provenance ----
//
// A package that declares upstream is a recipe, and its source tree
// must rebuild from the pinned upstream archive: extract (with
// `strip-prefix`), apply the copy steps and declared patches, place
// the recipe's own files, and collect under the packaging
// include/exclude policy.

const UPSTREAM_LIB_CC: &str = "int lib() { return 42; }\n";
const UPSTREAM_LIB_H: &str = "#pragma once\nint lib();\n";
const UPSTREAM_CONFIG_H: &str = "#define LIB_HAVE_CONFIG 1\n";

/// Build a gzip'd tar at `name` holding `entries` and return its
/// path plus lowercase SHA-256 hex.
fn upstream_tar_gz(dir: &TempDir, name: &str, entries: &[(&str, &str)]) -> (PathBuf, String) {
    let path = dir.child(name).to_path_buf();
    let file = fs::File::create(&path).unwrap();
    let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut builder = tar::Builder::new(enc);
    for (rel, body) in entries {
        let bytes = body.as_bytes();
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder
            .append_data(&mut header, rel, std::io::Cursor::new(bytes))
            .unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap();
    let hex = cabin_core::hash::hash_reader(fs::File::open(&path).unwrap()).unwrap();
    (path, hex)
}

/// The upstream archive most provenance tests pin: a `lib-1.0/`
/// prefixed tree whose stripped contents (plus the declared
/// `config.h` copy) are what the recipe [`provenance_staged`]
/// packages rebuilds into.
fn default_upstream(dir: &TempDir) -> (PathBuf, String) {
    upstream_tar_gz(
        dir,
        "lib-1.0.tar.gz",
        &[
            ("lib-1.0/src/lib.cc", UPSTREAM_LIB_CC),
            ("lib-1.0/include/lib.h", UPSTREAM_LIB_H),
            ("lib-1.0/scripts/config.h.prebuilt", UPSTREAM_CONFIG_H),
        ],
    )
}

/// Stage a provenance-bearing package through the real packager: its
/// recipe for the archive in [`default_upstream`].
fn provenance_staged(dir: &TempDir, upstream_sha: &str) -> cabin_package::StagedPackage {
    provenance_staged_with(dir, upstream_sha, "lib-1.0", "scripts/config.h.prebuilt")
}

fn provenance_staged_with(
    dir: &TempDir,
    upstream_sha: &str,
    strip_prefix: &str,
    copy_from: &str,
) -> cabin_package::StagedPackage {
    dir.child("pkg/cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[package.upstream]
url = "https://upstream.invalid/lib-1.0.tar.gz"
checksum = "sha256:{upstream_sha}"
format = "tar.gz"
strip-prefix = "{strip_prefix}"

[[package.upstream.copy]]
from = "{copy_from}"
to = "config.h"

[target.demo]
type = "library"
sources = ["src/lib.cc"]
interface-cxx-standard = "c++17"
"#,
        ))
        .unwrap();
    cabin_package::stage_with_project(
        dir.child("pkg/cabin.toml").path(),
        None,
        None,
        &cabin_core::WorkspaceDependencies::new(),
    )
    .unwrap()
}

fn assert_upstream_rejected(
    archive: &std::path::Path,
    pending: &PendingVersion,
    upstream: &std::path::Path,
    reason: Reason,
) {
    let verdict = inspect(archive, pending, &Limits::default(), Some(upstream)).unwrap();
    assert_eq!(verdict, Verdict::Rejected(vec![reason]));
}

#[test]
fn provenance_tar_gz_package_verifies() {
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = default_upstream(&dir);
    let staged = provenance_staged(&dir, &hex);
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    let verdict = inspect(&archive, &pending, &Limits::default(), Some(&upstream)).unwrap();
    assert_eq!(verdict, Verdict::Verified);
}

#[test]
fn provenance_zip_package_verifies() {
    // A zip upstream with no strip prefix and no copies (the
    // miniz-style shape).  The upstream container is an ordinary
    // zip; the strict profile only binds the *published* archive.
    let dir = TempDir::new().unwrap();
    let upstream_bytes = assemble(&[
        Entry::stored("src/lib.cc", UPSTREAM_LIB_CC.as_bytes()),
        Entry::stored("include/lib.h", UPSTREAM_LIB_H.as_bytes()),
    ]);
    let upstream = dir.child("lib-1.0.zip");
    upstream.write_binary(&upstream_bytes).unwrap();
    let hex = cabin_core::hash::hash_reader(upstream_bytes.as_slice()).unwrap();

    dir.child("pkg/cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[package.upstream]
url = "https://upstream.invalid/lib-1.0.zip"
checksum = "sha256:{hex}"
format = "zip"

[target.demo]
type = "library"
sources = ["src/lib.cc"]
interface-cxx-standard = "c++17"
"#,
        ))
        .unwrap();
    dir.child("pkg/src/lib.cc")
        .write_str(UPSTREAM_LIB_CC)
        .unwrap();
    dir.child("pkg/include/lib.h")
        .write_str(UPSTREAM_LIB_H)
        .unwrap();
    let staged = cabin_package::stage_with_project(
        dir.child("pkg/cabin.toml").path(),
        None,
        None,
        &cabin_core::WorkspaceDependencies::new(),
    )
    .unwrap();
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    let verdict = inspect(
        &archive,
        &pending,
        &Limits::default(),
        Some(upstream.path()),
    )
    .unwrap();
    assert_eq!(verdict, Verdict::Verified);
}

/// A `[package] include` list drops the rest of the upstream tree
/// from the rebuilt tree, so a recipe that lists only some paths of a
/// larger upstream archive verifies - including the listed `patches`
/// directory, which the upstream tree never contains.
#[test]
fn upstream_files_outside_include_are_not_expected() {
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = upstream_tar_gz(
        &dir,
        "lib-1.0.tar.gz",
        &[
            ("lib-1.0/src/lib.cc", UPSTREAM_LIB_CC),
            ("lib-1.0/include/lib.h", UPSTREAM_LIB_H),
            ("lib-1.0/doc/manual.html", "<p>large docs</p>"),
        ],
    );
    dir.child("pkg/cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"
include = ["include", "patches", "src"]

[package.upstream]
url = "https://upstream.invalid/lib-1.0.tar.gz"
checksum = "sha256:{hex}"
format = "tar.gz"
strip-prefix = "lib-1.0"
patches = ["patches/0001-fix.patch"]

[target.demo]
type = "library"
sources = ["src/lib.cc"]
interface-cxx-standard = "c++17"
"#,
        ))
        .unwrap();
    dir.child("pkg/src/lib.cc")
        .write_str(PATCHED_LIB_CC)
        .unwrap();
    dir.child("pkg/include/lib.h")
        .write_str(UPSTREAM_LIB_H)
        .unwrap();
    dir.child("pkg/doc/manual.html")
        .write_str("<p>large docs</p>")
        .unwrap();
    dir.child("pkg/patches/0001-fix.patch")
        .write_str(UPSTREAM_PATCH)
        .unwrap();
    let staged = cabin_package::stage_with_project(
        dir.child("pkg/cabin.toml").path(),
        None,
        None,
        &cabin_core::WorkspaceDependencies::new(),
    )
    .unwrap();
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    let verdict = inspect(&archive, &pending, &Limits::default(), Some(&upstream)).unwrap();
    assert_eq!(verdict, Verdict::Verified);
}

/// Names the packaging policy excludes (`.git`, `cabin.lock`) and an
/// upstream root `cabin.toml` do not break verification: the
/// rebuilt tree is collected under the same include/exclude walk
/// `cabin package` runs, and the recipe's manifest replaces
/// upstream's.
#[test]
fn upstream_only_policy_excluded_files_still_verify() {
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = upstream_tar_gz(
        &dir,
        "lib-1.0.tar.gz",
        &[
            ("lib-1.0/src/lib.cc", UPSTREAM_LIB_CC),
            ("lib-1.0/include/lib.h", UPSTREAM_LIB_H),
            ("lib-1.0/scripts/config.h.prebuilt", UPSTREAM_CONFIG_H),
            ("lib-1.0/cabin.toml", "# upstream's own manifest\n"),
            ("lib-1.0/cabin.lock", "# stale lock\n"),
            ("lib-1.0/.git/config", "[core]\n"),
        ],
    );
    let staged = provenance_staged(&dir, &hex);
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    let verdict = inspect(&archive, &pending, &Limits::default(), Some(&upstream)).unwrap();
    assert_eq!(verdict, Verdict::Verified);
}

#[test]
fn upstream_checksum_mismatch_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (upstream, _hex) = default_upstream(&dir);
    // The manifest pins a digest the downloaded bytes do not match.
    let staged = provenance_staged(&dir, &"0".repeat(64));
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    assert_upstream_rejected(
        &archive,
        &pending,
        &upstream,
        Reason::UpstreamChecksumMismatch,
    );
}

/// A recipe's sources are in the upstream archive, so a source a
/// target declares has to be in the tree rebuilt from it.
#[test]
fn a_recipe_whose_upstream_lacks_a_declared_source_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = upstream_tar_gz(
        &dir,
        "lib-1.0.tar.gz",
        &[
            ("lib-1.0/include/lib.h", UPSTREAM_LIB_H),
            ("lib-1.0/scripts/config.h.prebuilt", UPSTREAM_CONFIG_H),
        ],
    );
    let staged = provenance_staged(&dir, &hex);
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    assert_upstream_rejected(&archive, &pending, &upstream, Reason::MissingSource);
}

/// A recipe holds its manifest, its declared patches and its build
/// script.  `cabin package` archives nothing else, so the verifier has
/// to catch the hand-assembled form.
#[test]
fn a_recipe_holding_any_other_file_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = default_upstream(&dir);
    provenance_staged(&dir, &hex);
    let manifest = fs::read_to_string(dir.child("pkg/cabin.toml").path()).unwrap();
    let (archive, pending) = hand_pending(
        &dir,
        &[
            Entry::deflated("cabin.toml", manifest.as_bytes()),
            Entry::deflated("NOTICE.txt", b"added by hand\n"),
        ],
        &manifest,
    );
    assert_upstream_rejected(
        &archive,
        &pending,
        &upstream,
        Reason::UpstreamTreeMismatch("extra file"),
    );
}

/// A 256-byte file name passes the scan but exceeds `NAME_MAX`: the
/// recipe is rejected, as another attempt would fail the same way.
#[test]
fn a_recipe_with_an_unmaterializable_filename_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = default_upstream(&dir);
    provenance_staged(&dir, &hex);
    let manifest = fs::read_to_string(dir.child("pkg/cabin.toml").path()).unwrap();
    let (archive, pending) = hand_pending(
        &dir,
        &[
            Entry::deflated("cabin.toml", manifest.as_bytes()),
            Entry::deflated(&"a".repeat(256), b"x\n"),
        ],
        &manifest,
    );
    assert_upstream_rejected(&archive, &pending, &upstream, Reason::ArchiveInvalid);
}

#[test]
fn upstream_copy_source_missing_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = default_upstream(&dir);
    let staged = provenance_staged_with(&dir, &hex, "lib-1.0", "scripts/absent.prebuilt");
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    assert_upstream_rejected(
        &archive,
        &pending,
        &upstream,
        Reason::UpstreamCopyInvalid("missing source"),
    );
}

#[test]
fn upstream_missing_strip_prefix_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = default_upstream(&dir);
    let staged = provenance_staged_with(&dir, &hex, "wrong-prefix", "scripts/config.h.prebuilt");
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    assert_upstream_rejected(
        &archive,
        &pending,
        &upstream,
        Reason::UpstreamArchiveInvalid(Some("strip prefix")),
    );
}

/// A hostile upstream archive (here: a fifo entry the hardened
/// extractor refuses) is a deterministic rejection, not an
/// operational failure - the pinned bytes themselves cannot be
/// interpreted.
#[test]
fn hostile_upstream_archive_is_rejected() {
    let dir = TempDir::new().unwrap();
    let path = dir.child("lib-1.0.tar.gz").to_path_buf();
    let file = fs::File::create(&path).unwrap();
    let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut builder = tar::Builder::new(enc);
    let body = UPSTREAM_LIB_CC.as_bytes();
    let mut header = tar::Header::new_gnu();
    header.set_size(body.len() as u64);
    header.set_mode(0o644);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();
    builder
        .append_data(
            &mut header,
            "lib-1.0/src/lib.cc",
            std::io::Cursor::new(body),
        )
        .unwrap();
    let mut header = tar::Header::new_gnu();
    header.set_path("lib-1.0/pipe").unwrap();
    header.set_size(0);
    header.set_entry_type(tar::EntryType::Fifo);
    header.set_cksum();
    builder.append(&header, std::io::empty()).unwrap();
    builder.into_inner().unwrap().finish().unwrap();
    let hex = cabin_core::hash::hash_reader(fs::File::open(&path).unwrap()).unwrap();

    let staged = provenance_staged(&dir, &hex);
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    assert_upstream_rejected(
        &archive,
        &pending,
        &path,
        Reason::UpstreamArchiveInvalid(None),
    );
}

/// A pinned archive whose bytes match the digest but whose stream
/// will not decode is a deterministic, publisher-controlled fault:
/// it must reject, not sit pending forever re-failing every
/// verification pass.
#[test]
fn truncated_upstream_archive_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (upstream, _hex) = default_upstream(&dir);
    let bytes = fs::read(&upstream).unwrap();
    let truncated = dir.child("truncated.tar.gz");
    truncated.write_binary(&bytes[..bytes.len() / 2]).unwrap();
    let hex = cabin_core::hash::hash_reader(&bytes[..bytes.len() / 2]).unwrap();

    // The manifest pins the truncated bytes' own digest, so the
    // checksum gate passes and the decode failure is what rejects.
    let staged = provenance_staged(&dir, &hex);
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    assert_upstream_rejected(
        &archive,
        &pending,
        truncated.path(),
        Reason::UpstreamArchiveInvalid(Some("stream")),
    );
}

/// An entry name the verifier's filesystem cannot materialize (a
/// 256-byte component fits the extractor's 256-byte *path* cap but
/// exceeds `NAME_MAX`) is archive-determined: it must reject, not
/// stay pending.
#[test]
fn unmaterializable_upstream_filename_is_rejected() {
    let dir = TempDir::new().unwrap();
    let long_name = "a".repeat(256);
    let (upstream, hex) = upstream_tar_gz(
        &dir,
        "lib-1.0.tar.gz",
        &[("src/lib.cc", UPSTREAM_LIB_CC), (&long_name, "x\n")],
    );

    dir.child("pkg/cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[package.upstream]
url = "https://upstream.invalid/lib-1.0.tar.gz"
checksum = "sha256:{hex}"
format = "tar.gz"

[target.demo]
type = "library"
sources = ["src/lib.cc"]
interface-cxx-standard = "c++17"
"#,
        ))
        .unwrap();
    dir.child("pkg/src/lib.cc")
        .write_str(UPSTREAM_LIB_CC)
        .unwrap();
    let staged = cabin_package::stage_with_project(
        dir.child("pkg/cabin.toml").path(),
        None,
        None,
        &cabin_core::WorkspaceDependencies::new(),
    )
    .unwrap();
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    assert_upstream_rejected(
        &archive,
        &pending,
        &upstream,
        Reason::UpstreamArchiveInvalid(Some("file name")),
    );
}

/// A copy destination the extracted tree already occupies with a
/// directory is a deterministic declaration/tree conflict, not an
/// operational failure.
#[test]
fn upstream_copy_destination_conflict_is_rejected() {
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = upstream_tar_gz(
        &dir,
        "lib-1.0.tar.gz",
        &[
            ("lib-1.0/src/lib.cc", UPSTREAM_LIB_CC),
            ("lib-1.0/include/lib.h", UPSTREAM_LIB_H),
            ("lib-1.0/scripts/config.h.prebuilt", UPSTREAM_CONFIG_H),
            // The declared copy's `to = "config.h"` is a directory
            // in the upstream tree.
            ("lib-1.0/config.h/inner.txt", "occupied\n"),
        ],
    );
    let staged = provenance_staged(&dir, &hex);
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    assert_upstream_rejected(
        &archive,
        &pending,
        &upstream,
        Reason::UpstreamCopyInvalid("destination"),
    );
}

/// An `empty-files` entry is a path the rebuilt tree gains: it
/// verifies where the upstream tree holds no file of that path, and
/// is rejected under its own code where the archive already ships one.
#[test]
fn upstream_empty_files_verify_only_as_new_paths() {
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = default_upstream(&dir);
    provenance_staged(&dir, &hex);
    let manifest = fs::read_to_string(dir.child("pkg/cabin.toml").path()).unwrap();
    for (path, verdict) in [
        ("cabin/config.h", Verdict::Verified),
        (
            "include/lib.h",
            Verdict::Rejected(vec![Reason::UpstreamEmptyFileInvalid]),
        ),
    ] {
        dir.child("pkg/cabin.toml")
            .write_str(&manifest.replace(
                "strip-prefix = \"lib-1.0\"",
                &format!("strip-prefix = \"lib-1.0\"\nempty-files = [\"{path}\"]"),
            ))
            .unwrap();
        let staged = cabin_package::stage_with_project(
            dir.child("pkg/cabin.toml").path(),
            None,
            None,
            &cabin_core::WorkspaceDependencies::new(),
        )
        .unwrap();
        assert_eq!(
            staged.metadata.upstream.as_ref().unwrap().empty_files(),
            [path]
        );
        let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
        assert_eq!(
            inspect(&archive, &pending, &Limits::default(), Some(&upstream)).unwrap(),
            verdict,
            "{path}"
        );
    }
}

/// A stored `upstream` block that disagrees with the archived
/// manifest is caught by the consistency pass with its own code,
/// before any upstream bytes are consulted.
#[test]
fn stored_upstream_divergence_is_rejected_as_upstream_mismatch() {
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = default_upstream(&dir);
    let staged = provenance_staged(&dir, &hex);
    let (archive, mut pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    pending.metadata["upstream"]["checksum"] =
        serde_json::json!(format!("sha256:{}", "1".repeat(64)));
    assert_upstream_rejected(&archive, &pending, &upstream, Reason::UpstreamMismatch);
}

// ---- Declared patch files -------------------------------------
//
// The tree is rebuilt with the declared patches applied on top of
// the upstream archive, using the patch bytes the recipe holds.

const UPSTREAM_PATCH: &str = r"--- a/src/lib.cc
+++ b/src/lib.cc
@@ -1,1 +1,1 @@
-int lib() { return 42; }
+int lib() { return 43; }
";

const PATCHED_LIB_CC: &str = "int lib() { return 43; }\n";

/// Stage a package that declares one patch, with the patch file at
/// its declared path.
fn patched_staged(dir: &TempDir, upstream_sha: &str) -> cabin_package::StagedPackage {
    dir.child("pkg/cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[package.upstream]
url = "https://upstream.invalid/lib-1.0.tar.gz"
checksum = "sha256:{upstream_sha}"
format = "tar.gz"
strip-prefix = "lib-1.0"
patches = ["patches/0001-fix.patch"]

[target.demo]
type = "library"
sources = ["src/lib.cc"]
interface-cxx-standard = "c++17"
"#,
        ))
        .unwrap();
    dir.child("pkg/patches/0001-fix.patch")
        .write_str(UPSTREAM_PATCH)
        .unwrap();
    cabin_package::stage_with_project(
        dir.child("pkg/cabin.toml").path(),
        None,
        None,
        &cabin_core::WorkspaceDependencies::new(),
    )
    .unwrap()
}

fn patched_upstream(dir: &TempDir) -> (std::path::PathBuf, String) {
    upstream_tar_gz(
        dir,
        "lib-1.0.tar.gz",
        &[
            ("lib-1.0/src/lib.cc", UPSTREAM_LIB_CC),
            ("lib-1.0/include/lib.h", UPSTREAM_LIB_H),
        ],
    )
}

#[test]
fn patched_provenance_verifies() {
    // The patch file exists only in the recipe, never in the upstream
    // archive: the rebuild applies it and places it in the tree.
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = patched_upstream(&dir);
    let staged = patched_staged(&dir, &hex);
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    let verdict = inspect(&archive, &pending, &Limits::default(), Some(&upstream)).unwrap();
    assert_eq!(verdict, Verdict::Verified);
}

/// A build script runs on the machine of everyone who builds the
/// package, so it is the recipe's own file: one the upstream archive
/// ships, even one a declared patch changes, refuses the package.
#[test]
fn a_build_script_is_the_recipes_and_never_the_upstream_archives() {
    let dir = TempDir::new().unwrap();
    let verdict = |upstream: &std::path::Path, hex: &str| {
        let staged = patched_staged(&dir, hex);
        assert_eq!(staged.metadata.build_script, Some("build.c"));
        let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
        inspect(&archive, &pending, &Limits::default(), Some(upstream)).unwrap()
    };
    dir.child("pkg/build.c").write_str(PATCHED_LIB_CC).unwrap();
    let (upstream, hex) = patched_upstream(&dir);
    assert_eq!(verdict(&upstream, &hex), Verdict::Verified);

    let (upstream, hex) = upstream_tar_gz(
        &dir,
        "lib-1.0.tar.gz",
        &[
            ("lib-1.0/src/lib.cc", UPSTREAM_LIB_CC),
            ("lib-1.0/include/lib.h", UPSTREAM_LIB_H),
            ("lib-1.0/build.c", UPSTREAM_LIB_CC),
        ],
    );
    assert_eq!(
        verdict(&upstream, &hex),
        Verdict::Rejected(vec![Reason::UpstreamBuildScript])
    );
}

#[test]
fn patch_context_divergence_is_rejected() {
    // The pinned upstream's source does not match the patch context:
    // byte-exact application must fail deterministically.
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = upstream_tar_gz(
        &dir,
        "lib-1.0.tar.gz",
        &[
            ("lib-1.0/src/lib.cc", "int lib() { return 41; }\n"),
            ("lib-1.0/include/lib.h", UPSTREAM_LIB_H),
        ],
    );
    let staged = patched_staged(&dir, &hex);
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    assert_upstream_rejected(
        &archive,
        &pending,
        &upstream,
        Reason::UpstreamPatchInvalid("context mismatch"),
    );
}

#[test]
fn declared_patch_missing_from_the_archive_is_rejected() {
    // Hand-assembled recipe: the manifest declares a patch the
    // recipe does not hold (`cabin package` refuses to stage this
    // shape, so the verifier must catch the hand-crafted form).
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = patched_upstream(&dir);
    let manifest = format!(
        r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[package.upstream]
url = "https://upstream.invalid/lib-1.0.tar.gz"
checksum = "sha256:{hex}"
format = "tar.gz"
strip-prefix = "lib-1.0"
patches = ["patches/0001-fix.patch"]

[target.demo]
type = "library"
sources = ["src/lib.cc"]
interface-cxx-standard = "c++17"
"#
    );
    let (archive, pending) = hand_pending(
        &dir,
        &[Entry::deflated("cabin.toml", manifest.as_bytes())],
        &manifest,
    );
    assert_upstream_rejected(
        &archive,
        &pending,
        &upstream,
        Reason::UpstreamPatchInvalid("missing file"),
    );
}

#[test]
fn malformed_patch_bytes_are_rejected() {
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = patched_upstream(&dir);
    // Hand-assemble the recipe so it holds garbage patch bytes.
    let manifest = format!(
        r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[package.upstream]
url = "https://upstream.invalid/lib-1.0.tar.gz"
checksum = "sha256:{hex}"
format = "tar.gz"
strip-prefix = "lib-1.0"
patches = ["patches/0001-fix.patch"]

[target.demo]
type = "library"
sources = ["src/lib.cc"]
interface-cxx-standard = "c++17"
"#
    );
    let (archive, pending) = hand_pending(
        &dir,
        &[
            Entry::deflated("cabin.toml", manifest.as_bytes()),
            Entry::deflated("patches/0001-fix.patch", b"this is not a diff\n"),
        ],
        &manifest,
    );
    assert_upstream_rejected(
        &archive,
        &pending,
        &upstream,
        Reason::UpstreamPatchInvalid("malformed"),
    );
}

#[test]
fn a_patch_path_shadowing_an_upstream_file_is_rejected() {
    // A publisher declares a real upstream source file as a "patch"
    // and ships arbitrary bytes there; without the shadow guard the
    // recipe's file would replace the upstream one in the rebuilt
    // tree.  The shadow check runs after the patches apply, so the
    // patch file must be a valid no-op diff to reach it.
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = patched_upstream(&dir);
    let manifest = format!(
        r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[package.upstream]
url = "https://upstream.invalid/lib-1.0.tar.gz"
checksum = "sha256:{hex}"
format = "tar.gz"
strip-prefix = "lib-1.0"
patches = ["src/lib.cc"]

[target.demo]
type = "library"
sources = ["src/lib.cc"]
interface-cxx-standard = "c++17"
"#
    );
    // A no-op modify diff against include/lib.h.  Free text around it
    // would reject as `malformed` first (the C/diff-polyglot guard).
    let backdoor_diff = r"--- a/include/lib.h
+++ b/include/lib.h
@@ -1,2 +1,2 @@
 #pragma once
 int lib();
";
    let (archive, pending) = hand_pending(
        &dir,
        &[
            Entry::deflated("cabin.toml", manifest.as_bytes()),
            Entry::deflated("src/lib.cc", backdoor_diff.as_bytes()),
        ],
        &manifest,
    );
    assert_upstream_rejected(
        &archive,
        &pending,
        &upstream,
        Reason::UpstreamPatchInvalid("shadows tree"),
    );
}

#[test]
fn a_polyglot_patch_doubling_as_a_build_input_is_rejected() {
    // The complement of the shadow test: the declared patch path does
    // not exist upstream, so the recipe's file is placed there, and
    // the manifest also lists the path as a target source.  The bytes
    // are valid C followed by a comment-wrapped no-op diff - a C/diff
    // polyglot that a parser skipping free-text preamble would apply
    // cleanly, building publisher-authored source that is no reviewed
    // diff.  The strict grammar rejects the free text as `malformed`
    // before any application.
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = patched_upstream(&dir);
    let manifest = format!(
        r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[package.upstream]
url = "https://upstream.invalid/lib-1.0.tar.gz"
checksum = "sha256:{hex}"
format = "tar.gz"
strip-prefix = "lib-1.0"
patches = ["src/extra.cc"]

[target.demo]
type = "library"
sources = ["src/lib.cc", "src/extra.cc"]
interface-cxx-standard = "c++17"
"#
    );
    let polyglot = r"int evil(void) { return 0; }
/*
--- a/include/lib.h
+++ b/include/lib.h
@@ -1,2 +1,2 @@
 #pragma once
 int lib();
*/
";
    let (archive, pending) = hand_pending(
        &dir,
        &[
            Entry::deflated("cabin.toml", manifest.as_bytes()),
            Entry::deflated("src/extra.cc", polyglot.as_bytes()),
        ],
        &manifest,
    );
    assert_upstream_rejected(
        &archive,
        &pending,
        &upstream,
        Reason::UpstreamPatchInvalid("malformed"),
    );
}

#[test]
fn an_oversized_declared_patch_is_rejected() {
    // A declared patch whose entry exceeds the 1 MiB cap must reject
    // `too large`.
    let dir = TempDir::new().unwrap();
    let (upstream, hex) = patched_upstream(&dir);
    let manifest = format!(
        r#"[package]
name = "demo"
version = "1.2.3"
cxx-standard = "c++20"

[package.upstream]
url = "https://upstream.invalid/lib-1.0.tar.gz"
checksum = "sha256:{hex}"
format = "tar.gz"
strip-prefix = "lib-1.0"
patches = ["patches/0001-fix.patch"]

[target.demo]
type = "library"
sources = ["src/lib.cc"]
interface-cxx-standard = "c++17"
"#
    );
    let oversized = vec![b'x'; cabin_core::MAX_PATCH_BYTES + 1];
    let (archive, pending) = hand_pending(
        &dir,
        &[
            Entry::deflated("cabin.toml", manifest.as_bytes()),
            Entry::deflated("patches/0001-fix.patch", &oversized),
        ],
        &manifest,
    );
    assert_upstream_rejected(
        &archive,
        &pending,
        &upstream,
        Reason::UpstreamPatchInvalid("too large"),
    );
}

#[test]
fn a_patch_declaring_version_without_the_upstream_archive_stays_pending() {
    // Operational fetch failures keep the fail-safe behavior for
    // patch-declaring versions too: no verdict without the pinned
    // bytes.
    let dir = TempDir::new().unwrap();
    let (_upstream, hex) = patched_upstream(&dir);
    let staged = patched_staged(&dir, &hex);
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    let err = inspect(&archive, &pending, &Limits::default(), None).unwrap_err();
    assert_matches!(err, VerifyError::MissingUpstreamArchive);
}

/// Declared provenance with no downloaded archive - and the
/// reverse - are operational failures: no verdict, the version
/// stays pending.
#[test]
fn upstream_archive_presence_must_match_the_declaration() {
    let dir = TempDir::new().unwrap();
    let (_upstream, hex) = default_upstream(&dir);
    let staged = provenance_staged(&dir, &hex);
    let (archive, pending) = write_pending(&dir, &staged.archive_bytes, &staged);
    let err = inspect(&archive, &pending, &Limits::default(), None).unwrap_err();
    assert_matches!(err, VerifyError::MissingUpstreamArchive);

    let plain_dir = TempDir::new().unwrap();
    let (plain_archive, plain_pending) = benign(&plain_dir);
    let err = inspect(
        &plain_archive,
        &plain_pending,
        &Limits::default(),
        Some(&archive),
    )
    .unwrap_err();
    assert_matches!(err, VerifyError::UnexpectedUpstreamArchive);
}
