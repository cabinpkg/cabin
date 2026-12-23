//! Publish-request validation: body framing, the canonical metadata
//! schema, and the identity / checksum checks (`docs/remote-registry.md`,
//! "Publish").
//!
//! Everything here is pure and host-testable. The caller (the wasm32
//! glue) reads the body, computes the archive digest, and performs the
//! D1/R2 writes; this module decides whether the request is valid and
//! with which `400` detail it is not. Details are fixed strings - user
//! bytes are never echoed back.

use serde::Deserialize;

/// Cap on the total request body (frame headers + metadata + archive).
pub const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Cap on the metadata frame.  A canonical `cabin package` document is a
/// few KiB even for a dependency-heavy package.  Mirror of the client's
/// `cabin_publish::MAX_METADATA_BYTES`.
pub const MAX_METADATA_BYTES: usize = 256 * 1024;

/// Cap on how deeply the document nests arrays and objects, its own
/// object counting as one.  A canonical document nests six levels.
pub const MAX_METADATA_DEPTH: usize = 16;

/// Cap on the keys of each dependency table.  Mirror of the client's
/// `cabin_publish::MAX_DEPENDENCIES`.
pub const MAX_DEPENDENCIES: usize = 256;

/// The longest body whose metadata frame and archive both fit their
/// caps, `max_archive_bytes` being the publisher's class cap.  The whole
/// body is held in memory, so nothing longer is read.
#[must_use]
pub fn body_limit(max_archive_bytes: u64) -> usize {
    usize::try_from(max_archive_bytes)
        .unwrap_or(usize::MAX)
        .saturating_add(2 * size_of::<u32>() + MAX_METADATA_BYTES)
        .min(MAX_BODY_BYTES)
}

/// A decoded publish body frame:
/// `[u32 LE metadata_len][metadata][u32 LE archive_len][archive]`.
#[derive(Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    pub metadata: &'a [u8],
    pub archive: &'a [u8],
}

/// Decodes the length-prefixed publish body, enforcing [`MAX_BODY_BYTES`],
/// [`MAX_METADATA_BYTES`] and that the frame lengths account for the body
/// exactly.
///
/// # Errors
///
/// A fixed `400` detail string when the body or metadata frame is too
/// large, the body is truncated, or the frame lengths disagree with the
/// actual body length.
pub fn decode_frame(body: &[u8]) -> Result<Frame<'_>, &'static str> {
    if body.len() > MAX_BODY_BYTES {
        return Err(BODY_TOO_LARGE);
    }
    let (metadata, rest) = split_frame(body).ok_or(BAD_FRAMING)?;
    let (archive, rest) = split_frame(rest).ok_or(BAD_FRAMING)?;
    if !rest.is_empty() {
        return Err(BAD_FRAMING);
    }
    if metadata.len() > MAX_METADATA_BYTES {
        return Err(METADATA_TOO_LARGE);
    }
    Ok(Frame { metadata, archive })
}

/// Splits one `[u32 LE len][payload]` frame off the front of `bytes`.
fn split_frame(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let len = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    let rest = &bytes[4..];
    (len <= rest.len()).then(|| rest.split_at(len))
}

pub const BODY_TOO_LARGE: &str = "request body exceeds the 64 MiB limit";
pub const METADATA_TOO_LARGE: &str = "metadata frame exceeds the 256 KiB limit";
pub const METADATA_TOO_DEEP: &str = "metadata nests arrays and objects more than 16 levels deep";
pub const TOO_MANY_DEPENDENCIES: &str = "a dependency table declares more than 256 dependencies";
pub const BAD_FRAMING: &str = "malformed publish body framing";
pub const METADATA_NOT_JSON: &str = "metadata is not valid JSON";
pub const METADATA_NOT_CANONICAL: &str =
    "metadata does not match the canonical package metadata schema";
pub const UNSUPPORTED_SCHEMA: &str = "unsupported metadata schema";
pub const IDENTITY_MISMATCH: &str =
    "metadata name, version, or source path does not match the request URL";
pub const RECIPE_MISMATCH: &str = "a package is a recipe exactly when it declares upstream, and only a \
     cabin-ports package may be one";
pub const INVALID_NAME: &str = "invalid package name";
pub const RESERVED_NAME: &str = "package name is reserved";
/// The deterministic anti-typosquat reject (`docs/remote-registry.md`,
/// "Publish"): rendered by the glue when a publish would create
/// a new package whose name collides with a same-scope package under
/// `-`/`_` folding.
pub const NAME_TWIN_CONFLICT: &str =
    "package name conflicts with an existing package in this scope (differs only in '-' vs '_')";
pub const INVALID_VERSION: &str = "package version is not valid SemVer";
pub const IDENTITY_TOO_LONG: &str = "package name and version are too long";
pub const VERSION_BUILD_METADATA: &str = "package version must not carry build metadata; packaging corrections are published as \
     revisions of the same version";
pub const INVALID_DEPENDENCY_NAME: &str = "dependency keys in dependencies, dev-dependencies, and build-dependencies must be canonical \
     <scope>/<name> names";
pub const YANKED_AT_PUBLISH: &str = "yanked must be false at publish";
pub const CHECKSUM_MISMATCH: &str = "checksum does not match the archive bytes";
pub const NOT_ZIP: &str = "archive is not a zip container";
pub const INVALID_UPSTREAM_URL: &str = "upstream url must be https and must not embed credentials";
pub const INVALID_UPSTREAM_CHECKSUM: &str = "upstream checksum must be `sha256:` followed by 64 lowercase hexadecimal characters (sha256 \
     is the only supported algorithm)";
pub const UNSUPPORTED_UPSTREAM_FORMAT: &str = "upstream format must be \"tar.gz\" or \"zip\"";
pub const INVALID_UPSTREAM_STRIP_PREFIX: &str =
    "upstream strip-prefix must be a single relative path component";
pub const INVALID_UPSTREAM_COPY_PATH: &str =
    "upstream copy paths must be plain forward-slash relative paths naming two different files";
pub const TOO_MANY_UPSTREAM_COPIES: &str = "too many upstream copy steps";
pub const INVALID_UPSTREAM_FILL: &str = "upstream copy fill tables must map 1 to 64 C identifiers of \
     at most 64 bytes, in ascending order, to booleans or strings of at most 128 bytes without NUL";
pub const INVALID_UPSTREAM_PATCH_PATH: &str = "upstream patch paths must be plain forward-slash relative paths distinct from copy paths, \
     other patches, and the root manifest";
pub const TOO_MANY_UPSTREAM_PATCHES: &str = "too many upstream patch files";
pub const INVALID_UPSTREAM_EMPTY_FILE_PATH: &str = "upstream empty-files paths must be plain forward-slash relative paths distinct from copy \
     paths, patches, other empty files, and the root manifest";
pub const TOO_MANY_UPSTREAM_EMPTY_FILES: &str = "too many upstream empty-files entries";
pub const INVALID_LINKS: &str = "links entries must map valid target names to non-empty \
     native-library identities built from ASCII letters, digits, `.`, `_`, `+`, and `-`, \
     with each identity claimed at most once";
pub const LINKS_TARGET_NOT_LIBRARY: &str = "links claims must name library targets: each \
     claimed target needs a `standards` row that is not header-only";
pub const LINKS_NOT_SORTED: &str = "links targets must be listed in ascending order; the \
     canonical package metadata document renders the table name-sorted";

/// The scope of the Foundation Ports.
const PORTS_SCOPE: &str = "cabin-ports";

/// Mirror of the client-side `cabin_core::MAX_COPY_STEPS` cap.
const MAX_UPSTREAM_COPY_STEPS: usize = 16;

/// Mirror of the client-side `cabin_core::MAX_PATCH_FILES` cap.
const MAX_UPSTREAM_PATCH_FILES: usize = 16;

/// Mirror of the client-side `cabin_core::MAX_EMPTY_FILES` cap.
const MAX_UPSTREAM_EMPTY_FILES: usize = 16;
/// Mirrors of the client-side `cabin_core::upstream::MAX_FILL_KEYS`,
/// `MAX_FILL_KEY_BYTES`, and `MAX_FILL_VALUE_BYTES` caps.
const MAX_UPSTREAM_FILL_KEYS: usize = 64;
const MAX_UPSTREAM_FILL_KEY_BYTES: usize = 64;
const MAX_UPSTREAM_FILL_VALUE_BYTES: usize = 128;

/// The canonical per-version metadata document `cabin package` emits
/// (`cabin_package::metadata::PackageMetadata`), mirrored key for key.
/// Fields the service interprets are typed; fields it only stores and
/// serves back verbatim stay opaque. `deny_unknown_fields` makes client
/// drift a `400` here and a conformance-test failure in CI, never a
/// silently accepted document.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionMetadata {
    pub schema: u32,
    pub name: String,
    pub version: String,
    /// `name -> requirement string | rich table`. Keys must be
    /// canonical `<scope>/<name>` names ([`validate_metadata`]);
    /// values are stored verbatim.
    pub dependencies: serde_json::Map<String, serde_json::Value>,
    /// Like `dependencies`: keys must be canonical `<scope>/<name>`
    /// names; values stay opaque. `default` (not `Option`): the
    /// canonical document omits the empty map, but an explicit `null`
    /// must stay non-canonical rather than alias the omission.
    #[serde(rename = "dev-dependencies", default)]
    pub dev_dependencies: serde_json::Map<String, serde_json::Value>,
    /// Like `dev-dependencies`, for `[build-dependencies]`.
    #[serde(rename = "build-dependencies", default)]
    pub build_dependencies: serde_json::Map<String, serde_json::Value>,
    pub features: Option<serde_json::Value>,
    pub profiles: Option<serde_json::Value>,
    pub toolchain: Option<serde_json::Value>,
    pub build: Option<serde_json::Value>,
    pub compiler_wrapper: Option<serde_json::Value>,
    pub language: Option<serde_json::Value>,
    /// Stored and served back verbatim; [`validate_metadata`] looks up
    /// each `links` target's row (and its `header-only` flag) to mirror
    /// the client's library-only rule.  Row values are otherwise
    /// uninterpreted.
    pub standards: Option<serde_json::Value>,
    /// Per-target `links` native-library identity claims.  Typed as
    /// a map so [`validate_metadata`] can mirror the client's
    /// grammar and per-package uniqueness rules synchronously.
    /// `default` (not `Option`) like `dev-dependencies`: the
    /// canonical document omits the empty map, so an explicit `null`
    /// must stay non-canonical rather than alias the omission (a
    /// stored `null` would break every index consumer's loader).
    /// An explicit `{}` is rejected too: the canonical document never
    /// carries one.
    #[serde(default, deserialize_with = "non_empty_links_map")]
    pub links: serde_json::Map<String, serde_json::Value>,
    /// Optional `[package.upstream]` provenance.  Typed (unlike the
    /// opaque blocks above) so [`validate_metadata`] can gatekeep the
    /// declared URL / digest / format shape synchronously; the
    /// authoritative deep validation stays with the client parser and
    /// the external verifier's metadata-equality pass.
    pub upstream: Option<UpstreamMetadata>,
    /// `[package] license` SPDX expression, stored and served back
    /// verbatim.  Required: a published package always declares one.
    /// Only its presence, JSON type and non-blankness are checked here: the
    /// verifier's metadata-equality pass requires it to equal what the
    /// archived manifest's SPDX-validated field derives.
    pub license: String,
    /// The verifier checks these optional catalog fields against the
    /// validated manifest and the archive's actual file names.
    pub description: Option<String>,
    pub repository: Option<String>,
    pub homepage: Option<String>,
    pub documentation: Option<String>,
    pub readme: Option<String>,
    #[serde(rename = "license-file")]
    pub license_file: Option<String>,
    pub keywords: Option<Vec<String>>,
    /// The build script in the archive's root, `build.c` or
    /// `build.cpp` ([`validate_metadata`]), stored and served back
    /// verbatim.  Absent and explicit `null` both deserialize to
    /// `None`, as for `strip-prefix`: the verifier's metadata-equality
    /// pass refuses a stored value it does not derive from the
    /// archive, a `null` included.
    #[serde(rename = "build-script")]
    pub build_script: Option<String>,
    pub yanked: bool,
    pub checksum: String,
    pub source: SourceMetadata,
}

/// The metadata document's `source` block.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceMetadata {
    #[serde(rename = "type")]
    pub kind: String,
    pub path: String,
    pub format: String,
}

/// The metadata document's optional `upstream` block, mirroring the
/// client's `[package.upstream]` wire shape.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstreamMetadata {
    pub url: String,
    /// Algorithm-prefixed checksum claim (`sha256:<64 lowercase
    /// hex>`), carried on the wire exactly as the manifest spells it.
    pub checksum: String,
    pub format: String,
    /// Absent and explicit `null` both deserialize to `None`; the
    /// canonical document omits the field, and a non-canonical
    /// explicit `null` is caught by the verifier's metadata-equality
    /// pass rather than by a `400` here.
    #[serde(rename = "strip-prefix")]
    pub strip_prefix: Option<String>,
    /// Declared unified-diff patch files, applied after the copy
    /// steps; the external verifier enforces them, this mirror only
    /// gatekeeps the path shapes.
    #[serde(default)]
    pub patches: Vec<String>,
    /// Files the rebuilt tree gains with zero bytes; gatekept like
    /// `patches`.
    #[serde(default, rename = "empty-files")]
    pub empty_files: Vec<String>,
    #[serde(default)]
    pub copy: Vec<UpstreamCopyMetadata>,
}

/// One `upstream.copy` step.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstreamCopyMetadata {
    pub from: String,
    pub to: String,
    /// Placeholder values for a filled template; absent for a plain
    /// copy.  An explicit `null` is left to the verifier's
    /// metadata-equality pass, as for `strip-prefix`.
    pub fill: Option<serde_json::Map<String, serde_json::Value>>,
}

/// Lexical mirror of the client's upstream provenance rules
/// (`cabin_core::UpstreamProvenance::new`).  Deliberately a strict
/// subset - the client's `url::Url` parse is the authority, and the
/// external verifier's metadata-equality pass re-derives the whole
/// document from the archived manifest - so an honest client is never
/// rejected here, while an obviously malformed hand-crafted document
/// never enters the pending queue.  The URL arrives in `url::Url`'s
/// normalized serialization, so the scheme is already lowercase and
/// userinfo appears in the authority iff credentials were embedded.
fn validate_upstream(upstream: &UpstreamMetadata) -> Result<(), &'static str> {
    // 2048 mirrors the client's `MAX_URL_BYTES`.
    if upstream.url.len() > 2048 {
        return Err(INVALID_UPSTREAM_URL);
    }
    let authority = upstream
        .url
        .strip_prefix("https://")
        .ok_or(INVALID_UPSTREAM_URL)?;
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(INVALID_UPSTREAM_URL);
    }
    if !crate::checksum::is_canonical(&upstream.checksum) {
        return Err(INVALID_UPSTREAM_CHECKSUM);
    }
    if upstream.format != "tar.gz" && upstream.format != "zip" {
        return Err(UNSUPPORTED_UPSTREAM_FORMAT);
    }
    // 254 mirrors the client's bound (the archive entry-path cap
    // minus the shortest child, `/` plus one byte); the finer
    // portability rules stay client-side (subset, not authority).
    if let Some(prefix) = &upstream.strip_prefix
        && (prefix.is_empty()
            || prefix.len() > 254
            || prefix == "."
            || prefix == ".."
            || prefix.contains('/')
            || prefix.contains('\\'))
    {
        return Err(INVALID_UPSTREAM_STRIP_PREFIX);
    }
    if upstream.copy.len() > MAX_UPSTREAM_COPY_STEPS {
        return Err(TOO_MANY_UPSTREAM_COPIES);
    }
    for step in &upstream.copy {
        for path in [step.from.as_str(), step.to.as_str()] {
            if unsafe_relative_path(path) {
                return Err(INVALID_UPSTREAM_COPY_PATH);
            }
        }
        // The collision fold matches the client and the archive's
        // conflict rule.
        if collision_fold(&step.from) == collision_fold(&step.to) {
            return Err(INVALID_UPSTREAM_COPY_PATH);
        }
        // The archive entry backing `from` carries the unstripped
        // prefix, so the combined length is what the entry-path cap
        // binds.
        if let Some(prefix) = &upstream.strip_prefix
            && prefix.len() + 1 + step.from.len() > 256
        {
            return Err(INVALID_UPSTREAM_COPY_PATH);
        }
        if let Some(fill) = &step.fill
            && !valid_fill(fill)
        {
            return Err(INVALID_UPSTREAM_FILL);
        }
    }
    // Pairwise plan consistency, mirroring the client rule: two
    // plan paths that fold together without being byte-identical,
    // or where one is a parent directory of the other, could only
    // ever produce a rejection at verification time.
    let plan_paths: Vec<&str> = upstream
        .copy
        .iter()
        .flat_map(|step| [step.from.as_str(), step.to.as_str()])
        .collect();
    for (index, first) in plan_paths.iter().enumerate() {
        for second in &plan_paths[index + 1..] {
            if first == second {
                continue;
            }
            if folded_paths_conflict(&collision_fold(first), &collision_fold(second)) {
                return Err(INVALID_UPSTREAM_COPY_PATH);
            }
        }
    }
    validate_upstream_patches(&upstream.patches, &plan_paths)?;
    // An empty file is likewise a new file of the rebuilt tree.
    if upstream.empty_files.len() > MAX_UPSTREAM_EMPTY_FILES {
        return Err(TOO_MANY_UPSTREAM_EMPTY_FILES);
    }
    let others: Vec<&str> = plan_paths
        .iter()
        .copied()
        .chain(upstream.patches.iter().map(String::as_str))
        .collect();
    if placed_paths_conflict(&upstream.empty_files, &others) {
        return Err(INVALID_UPSTREAM_EMPTY_FILE_PATH);
    }
    Ok(())
}

/// Mirror of `cabin_core::UpstreamCopy::with_fill`'s table rules, plus
/// the canonical key order, which the read plane serves verbatim (as
/// for `links`).
fn valid_fill(fill: &serde_json::Map<String, serde_json::Value>) -> bool {
    (1..=MAX_UPSTREAM_FILL_KEYS).contains(&fill.len())
        && fill.keys().is_sorted()
        && fill.iter().all(|(key, value)| {
            key.len() <= MAX_UPSTREAM_FILL_KEY_BYTES
                && key
                    .bytes()
                    .next()
                    .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
                && key
                    .bytes()
                    .all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
                && match value {
                    serde_json::Value::Bool(_) => true,
                    serde_json::Value::String(value) => {
                        value.len() <= MAX_UPSTREAM_FILL_VALUE_BYTES && !value.contains('\0')
                    }
                    _ => false,
                }
        })
}

/// The collision fold shared with the client (`cabin-core`'s
/// `collision_fold`, which says why each step is there): canonical
/// decomposition, Unicode lowercasing, uppercasing and lowercasing
/// again (which together map `ß` onto `ss` and `ς` onto `σ`), then
/// NFC, so declarations whose spellings alias on a case- or
/// normalization-insensitive filesystem are rejected at publish just
/// as the client and verifier reject them.
fn collision_fold(value: &str) -> String {
    let folded = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd()
        .normalize(value)
        .to_lowercase()
        .to_uppercase()
        .to_lowercase();
    match icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(&folded) {
        std::borrow::Cow::Borrowed(_) => folded,
        std::borrow::Cow::Owned(normalized) => normalized,
    }
}

/// The lexical shape shared by copy and patch paths. 256 / 255 mirror
/// the client's archive-path and `NAME_MAX` component caps; the finer
/// portability rules stay client-side.
fn unsafe_relative_path(path: &str) -> bool {
    path.is_empty()
        || path.len() > 256
        || path.starts_with('/')
        || path.contains('\\')
        || path.split('/').any(|component| {
            component.is_empty() || component.len() > 255 || component == "." || component == ".."
        })
}

/// Whether two [`collision_fold`]ed paths alias or one is a parent
/// directory of the other.
fn folded_paths_conflict(first: &str, second: &str) -> bool {
    first == second
        || second.starts_with(&format!("{first}/"))
        || first.starts_with(&format!("{second}/"))
}

/// Lexical mirror of the client's patch-path rules: the same path
/// shape as copy paths, and the guaranteed-dead-end conflict set - a
/// patch file is placed in the rebuilt tree at its own path, so
/// any collision (byte-identical, case-folded, or nesting) with a
/// copy path, another patch, or the root manifest is rejected.
fn validate_upstream_patches(patches: &[String], plan_paths: &[&str]) -> Result<(), &'static str> {
    if patches.len() > MAX_UPSTREAM_PATCH_FILES {
        return Err(TOO_MANY_UPSTREAM_PATCHES);
    }
    if placed_paths_conflict(patches, plan_paths) {
        return Err(INVALID_UPSTREAM_PATCH_PATH);
    }
    Ok(())
}

/// Whether a path of `placed` - files put in the rebuilt tree at their
/// own paths - is unsafe, or aliases or nests (byte-identical
/// repeats included) with a later entry, a path of `others`, or the
/// root manifest.
fn placed_paths_conflict(placed: &[String], others: &[&str]) -> bool {
    placed.iter().enumerate().any(|(index, path)| {
        if unsafe_relative_path(path) {
            return true;
        }
        let folded = collision_fold(path);
        placed[index + 1..]
            .iter()
            .map(String::as_str)
            .chain(others.iter().copied())
            .chain(std::iter::once("cabin.toml"))
            .any(|other| folded_paths_conflict(&folded, &collision_fold(other)))
    })
}

/// Package names accepted at publish: both parts of the canonical
/// `<scope>/<name>`, under exactly the read-route grammars
/// (`routes::is_valid_scope`, `routes::is_valid_name`) - what cannot be
/// published cannot be routed to, and vice versa.
fn is_valid_publish_name(scope: &str, name: &str) -> bool {
    crate::routes::is_valid_scope(scope) && crate::routes::is_valid_name(name)
}

/// The canonical per-revision archive path a package document's
/// `source` block carries, relative to the document; the local file
/// registry writes the same layout.
#[must_use]
pub fn source_path(scope: &str, name: &str, version: &str, revision: &str) -> String {
    format!(
        "../../{}",
        crate::publication::archive_key(scope, name, version, revision)
    )
}

/// Validates the metadata frame against the request URL's `scope` /
/// `name` / `version` segments and the archive's computed
/// `revision` (its digest's leading hex prefix - the caller hashes
/// the archive first), in the documented order: nesting depth, every
/// structured block an object, parse (unknown fields rejected), schema,
/// a non-blank `license`, URL identity (the document's `name` is the
/// full `<scope>/<name>`, and the archive path its `source` block
/// implies embeds the scope twice - directory and filename - plus the
/// packaging revision), scope and
/// name charsets, the reserved-name list (`crate::names`, package
/// part only), `SemVer`, `dependencies` / `dev-dependencies` /
/// `build-dependencies` keys, the
/// `build-script` name, the `links` claims
/// (`validate_links`), the optional `upstream` block's lexical
/// provenance rules ([`validate_upstream`]), `yanked`. The
/// checksum is checked separately by [`verify_checksum`] once the
/// caller has digested the archive bytes.
///
/// # Errors
///
/// The fixed `400` detail string for the first check that fails.
pub fn validate_metadata(
    url_scope: &str,
    url_name: &str,
    url_version: &str,
    revision: &str,
    metadata: &[u8],
) -> Result<VersionMetadata, &'static str> {
    if nests_deeper_than(metadata, MAX_METADATA_DEPTH) {
        return Err(METADATA_TOO_DEEP);
    }
    // A frame that is not JSON passes, for the parse below to report.
    if serde_json::from_slice(metadata).is_ok_and(|document| !blocks_are_objects(&document)) {
        return Err(METADATA_NOT_CANONICAL);
    }
    let parsed: VersionMetadata = match serde_json::from_slice(metadata) {
        Ok(parsed) => parsed,
        Err(err) if err.is_syntax() || err.is_eof() => return Err(METADATA_NOT_JSON),
        Err(_) => return Err(METADATA_NOT_CANONICAL),
    };
    // A schema the verification pipeline cannot judge must never
    // enter the pending queue: it would sit pending forever and
    // trip the stuck-verifier alert.
    if parsed.schema != 1 {
        return Err(UNSUPPORTED_SCHEMA);
    }
    // Canonical metadata carries an SPDX-validated expression, never a
    // blank one; the server does not take that on the client's word.
    if parsed.license.trim().is_empty() {
        return Err(METADATA_NOT_CANONICAL);
    }
    let canonical_name = format!("{url_scope}/{url_name}");
    if parsed.name != canonical_name
        || parsed.version != url_version
        || !matches!(parsed.source.kind.as_str(), "archive" | "recipe")
        || parsed.source.format != "zip"
        || parsed.source.path != source_path(url_scope, url_name, url_version, revision)
    {
        return Err(IDENTITY_MISMATCH);
    }
    // A recipe is rebuilt on its user's machine from the upstream
    // archive it pins, so only the reviewed ports scope publishes one;
    // and what declares `upstream` is a recipe, as the verifier
    // derives from the archived manifest.
    let recipe = parsed.source.kind == "recipe";
    if (recipe && url_scope != PORTS_SCOPE) || recipe != parsed.upstream.is_some() {
        return Err(RECIPE_MISMATCH);
    }
    if !is_valid_publish_name(url_scope, url_name) {
        return Err(INVALID_NAME);
    }
    // Only the package part: a reserved scope can never be claimed
    // (the claim flow refuses it), so no token ever holds membership
    // in one and the membership 403 answers first.
    if crate::names::is_reserved(url_name) {
        return Err(RESERVED_NAME);
    }
    match semver::Version::parse(url_version) {
        Err(_) => return Err(INVALID_VERSION),
        // Registry versions are plain upstream versions: the
        // packaging axis is the revision id, so any build metadata
        // (including the retired `+cabin.N` shape) is rejected.
        Ok(parsed) if !parsed.build.is_empty() => return Err(VERSION_BUILD_METADATA),
        Ok(_) => {}
    }
    // Neither grammar bounds a length, and no client could store a
    // vendored copy of an archive whose file name is longer. The
    // archive key adds `archives/`, the scope and the name again, and
    // two separators, so a file name that fits keeps it under 505
    // bytes, inside the 1,024 R2 stores a key in: a verified revision
    // R2 refused would never be placed, and would stay listed for
    // placement ahead of every later one.
    let file = crate::publication::archive_file_name(url_scope, url_name, url_version, revision);
    if file.len() > crate::publication::MAX_FILE_NAME_BYTES {
        return Err(IDENTITY_TOO_LONG);
    }
    // Registry dependency maps key on canonical scoped names: a bare
    // key could never resolve against this registry (the read plane
    // has no bare-name route), and published metadata is immutable,
    // so one admitted here would be a permanent dark edge in the
    // reverse-dependency graph. Dev- and build-dependency keys denote
    // registry packages too (they resolve when building the package's
    // own tests, or its build script), so the same grammar applies.
    for map in [
        &parsed.dependencies,
        &parsed.dev_dependencies,
        &parsed.build_dependencies,
    ] {
        if map.len() > MAX_DEPENDENCIES {
            return Err(TOO_MANY_DEPENDENCIES);
        }
        for key in map.keys() {
            let scoped = key.split_once('/').is_some_and(|(scope, name)| {
                crate::routes::is_valid_scope(scope)
                    && crate::routes::is_valid_name(name)
                    && !crate::names::is_device_stem(scope)
                    && !crate::names::is_device_stem(name)
            });
            if !scoped {
                return Err(INVALID_DEPENDENCY_NAME);
            }
        }
    }
    if let Some(script) = &parsed.build_script
        && !matches!(script.as_str(), "build.c" | "build.cpp")
    {
        return Err(METADATA_NOT_CANONICAL);
    }
    validate_links(&parsed.links, parsed.standards.as_ref())?;
    if let Some(upstream) = &parsed.upstream {
        validate_upstream(upstream)?;
    }
    if parsed.yanked {
        return Err(YANKED_AT_PUBLISH);
    }
    Ok(parsed)
}

/// Whether `json` opens more than `limit` arrays and objects inside one
/// another, read off the bytes without building anything.
fn nests_deeper_than(json: &[u8], limit: usize) -> bool {
    let (mut depth, mut in_string, mut escaped) = (0_usize, false, false);
    for &byte in json {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if in_string => escaped = true,
            b'"' => in_string = !in_string,
            b'{' | b'[' if !in_string => depth += 1,
            b'}' | b']' if !in_string => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth > limit {
            return true;
        }
    }
    false
}

/// Whether the document and each block [`VersionMetadata`] types as a
/// struct is a JSON object, the one spelling the format has.
fn blocks_are_objects(document: &serde_json::Value) -> bool {
    let upstream = &document["upstream"];
    document.is_object()
        && document["source"].is_object()
        && (upstream.is_null()
            || upstream.is_object()
                && upstream["copy"]
                    .as_array()
                    .is_none_or(|steps| steps.iter().all(serde_json::Value::is_object)))
}

/// Mirror of the client's `cabin_core::TargetName` grammar, pinned by
/// a parity test.
fn is_valid_target_name(target: &str) -> bool {
    !target.is_empty()
        && target != "."
        && target != ".."
        && !target.starts_with('.')
        && !target.starts_with('-')
        && target
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        // What Windows would read as another name or a device.
        && !target.ends_with('.')
        && !crate::names::is_device_stem(target.split('.').next().unwrap_or_default())
}

/// The canonical document omits `links` when no target claims, so a
/// present-but-empty map can never be canonical.
fn non_empty_links_map<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<serde_json::Map<String, serde_json::Value>, D::Error> {
    let map = serde_json::Map::deserialize(deserializer)?;
    if map.is_empty() {
        return Err(serde::de::Error::custom(
            "links must be omitted when no target claims an identity",
        ));
    }
    Ok(map)
}

/// Lexical mirror of the client's `links` rules
/// (`cabin_core::validate_links_identity` plus the target-name
/// grammar and `Package`-level target-name and claim uniqueness), like
/// [`validate_upstream`]: a strict subset, so an honest client is
/// never rejected here, and a hand-crafted document cannot park an
/// entry that could only fail at verification time.
///
/// The library-only rule is mirrored through the document's own
/// `standards` table: publish writes a row there for every
/// library-like target, so each claim must name a row that is not
/// `header-only`.  Without this, a hand-crafted document could
/// store a claim every client-side index loader then refuses to
/// load - the registry must never serve an entry its consumers
/// reject.  Row *values* stay otherwise uninterpreted; deep shape
/// validation remains with the client parser and the verifier.
///
/// # Errors
///
/// [`INVALID_LINKS`] for a non-string value, a malformed target key
/// or identity, or a repeated identity.
/// [`LINKS_NOT_SORTED`] when the targets are not in ascending order.
/// [`LINKS_TARGET_NOT_LIBRARY`] for a claim whose target has no
/// `standards` row or is header-only.
fn validate_links(
    links: &serde_json::Map<String, serde_json::Value>,
    standards: Option<&serde_json::Value>,
) -> Result<(), &'static str> {
    let mut seen: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    // A package's target names never differ only in letter case.
    let mut targets = std::collections::BTreeSet::new();
    for (target, value) in links {
        if !is_valid_target_name(target) || !targets.insert(target.to_ascii_lowercase()) {
            return Err(INVALID_LINKS);
        }
        let Some(identity) = value.as_str() else {
            return Err(INVALID_LINKS);
        };
        let valid_identity = !identity.is_empty()
            && identity
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'));
        if !valid_identity || !seen.insert(identity) {
            return Err(INVALID_LINKS);
        }
    }
    // Canonical key order is part of the accepted shape: the read
    // plane serves a stored table verbatim, and the canonical document
    // renders it name-sorted; `preserve_order` keeps the wire order
    // observable here.  After the grammar pass, so a
    // table violating both reports the grammar error first.
    let mut previous: Option<&str> = None;
    for target in links.keys() {
        if previous.is_some_and(|earlier| earlier.as_bytes() >= target.as_bytes()) {
            return Err(LINKS_NOT_SORTED);
        }
        previous = Some(target);
    }
    // Cross-table pass last, matching the client loader's ordering:
    // a table violating both reports the grammar/uniqueness error.
    for target in links.keys() {
        let row = standards
            .and_then(|s| s.get("targets"))
            .and_then(|targets| targets.get(target));
        let library_row = row.is_some_and(|row| {
            row.get("header-only").and_then(serde_json::Value::as_bool) != Some(true)
        });
        if !library_row {
            return Err(LINKS_TARGET_NOT_LIBRARY);
        }
    }
    Ok(())
}

/// Compares the metadata's claimed checksum against the canonical
/// `sha256:<64 lowercase hex>` value the server computed from the
/// uploaded archive bytes.
///
/// # Errors
///
/// [`CHECKSUM_MISMATCH`] (a `400` detail) unless the claim equals
/// `computed` exactly.
pub fn verify_checksum(metadata: &VersionMetadata, computed: &str) -> Result<(), &'static str> {
    if metadata.checksum == computed {
        Ok(())
    } else {
        Err(CHECKSUM_MISMATCH)
    }
}

/// Cheap, fixed-offset container fast-fail for the strict zip profile:
/// the body must open with a local-file-header signature and close with an
/// End Of Central Directory record sitting at exactly `len - 22` (a single
/// disk, no EOCD comment, and a central directory that ends where the EOCD
/// begins). The profile forbids EOCD comments precisely so this stays an
/// O(1) read instead of a scan back from the tail.
///
/// This is only the container gate. The full profile - compression
/// method, general-purpose bits, extra fields, local-vs-central agreement,
/// CRCs - lives in the async verifier (`docs/archive-format.md`);
/// signature-shaped garbage that clears this check enters the pending
/// queue and burns only bounded verifier work under the existing
/// size / rate / quota controls.
///
/// # Errors
///
/// [`NOT_ZIP`] (a `400` detail) for any body that is not a well-formed
/// single-disk zip container.
pub fn sanity_check_zip(archive: &[u8]) -> Result<(), &'static str> {
    if archive.len() < 22 || !archive.starts_with(b"PK\x03\x04") {
        return Err(NOT_ZIP);
    }
    let eocd = archive.len() - 22;
    let u16_at = |off: usize| u16::from_le_bytes([archive[off], archive[off + 1]]);
    let u32_at = |off: usize| {
        u32::from_le_bytes([
            archive[off],
            archive[off + 1],
            archive[off + 2],
            archive[off + 3],
        ])
    };
    let signature_ok = &archive[eocd..eocd + 4] == b"PK\x05\x06";
    let disks_zero = u16_at(eocd + 4) == 0 && u16_at(eocd + 6) == 0;
    let comment_zero = u16_at(eocd + 20) == 0;
    let cd_size = u32_at(eocd + 12);
    let cd_offset = u32_at(eocd + 16);
    // Widen before summing: on wasm32 both fields near `u32::MAX` would
    // overflow a 32-bit `usize`.
    let layout_ok = u64::from(cd_offset) + u64::from(cd_size) + 22 == archive.len() as u64;
    if signature_ok && disks_zero && comment_zero && layout_ok {
        Ok(())
    } else {
        Err(NOT_ZIP)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(metadata: &[u8], archive: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&u32::try_from(metadata.len()).unwrap().to_le_bytes());
        body.extend_from_slice(metadata);
        body.extend_from_slice(&u32::try_from(archive.len()).unwrap().to_le_bytes());
        body.extend_from_slice(archive);
        body
    }

    /// The fixture revision every test document embeds in its source
    /// path; `validate_metadata` receives the same value.
    const REV: &str = "0011223344556677";

    fn metadata_json(scope: &str, name: &str, version: &str) -> String {
        format!(
            r#"{{
  "schema": 1,
  "name": "{scope}/{name}",
  "version": "{version}",
  "dependencies": {{}},
  "license": "MIT",
  "yanked": false,
  "checksum": "sha256:aa",
  "source": {{
    "type": "archive",
    "path": "../../archives/{scope}/{name}/{scope}-{name}-{version}-{REV}.zip",
    "format": "zip"
  }}
}}"#
        )
    }

    #[test]
    fn validate_metadata_bounds_depth_and_dependency_count() {
        let check = |member: &str| {
            let body = metadata_json("fmtlib", "fmt", "10.2.1").replace(
                "\"dependencies\": {},",
                &format!("\"dependencies\": {{}},\n  {member},"),
            );
            validate_metadata("fmtlib", "fmt", "10.2.1", REV, body.as_bytes()).map(|_| ())
        };
        // The document's own object is the first level.
        let nested = |depth: usize| {
            format!(
                r#""features": {}{}"#,
                "[".repeat(depth - 1),
                "]".repeat(depth - 1)
            )
        };
        assert_eq!(check(&nested(MAX_METADATA_DEPTH)), Ok(()));
        assert_eq!(
            check(&nested(MAX_METADATA_DEPTH + 1)),
            Err(METADATA_TOO_DEEP)
        );
        // Brackets in a string are text.
        assert_eq!(
            check(&format!(r#""features": "\\\"{}""#, "[{".repeat(20))),
            Ok(())
        );

        let table = |count: usize| {
            let entries: Vec<_> = (0..count).map(|i| format!(r#""a/p{i}": "1""#)).collect();
            format!(r#""build-dependencies": {{{}}}"#, entries.join(","))
        };
        assert_eq!(check(&table(MAX_DEPENDENCIES)), Ok(()));
        assert_eq!(
            check(&table(MAX_DEPENDENCIES + 1)),
            Err(TOO_MANY_DEPENDENCIES)
        );
    }

    #[test]
    fn validate_metadata_reads_blocks_from_objects_only() {
        let object = |document| blocks_are_objects(&document);
        assert!(object(serde_json::json!({ "source": {} })));
        assert!(object(serde_json::json!({
            "source": {}, "upstream": { "copy": [{}] }
        })));
        assert!(!object(serde_json::json!([{ "source": {} }])));
        assert!(!object(serde_json::json!({ "source": [] })));
        assert!(!object(serde_json::json!({ "source": {}, "upstream": [] })));
        assert!(!object(serde_json::json!({
            "source": {}, "upstream": { "copy": [[]] }
        })));

        // And publish holds the frame to it: `source` as its three wire
        // members in order.
        let document = metadata_json("fmtlib", "fmt", "10.2.1");
        let source = format!(
            r#"["archive", "{}", "zip"]"#,
            source_path("fmtlib", "fmt", "10.2.1", REV)
        );
        let start = document
            .find("\"source\"")
            .expect("fixture has a source block");
        let body = format!("{}\"source\": {source}\n}}", &document[..start]);
        serde_json::from_str::<VersionMetadata>(&body).expect("the array spelling decodes");
        assert_eq!(
            validate_metadata("fmtlib", "fmt", "10.2.1", REV, body.as_bytes()).map(|_| ()),
            Err(METADATA_NOT_CANONICAL)
        );
    }

    #[test]
    fn decode_frame_round_trips_and_rejects_slack_or_truncation() {
        let body = frame(b"meta", b"archive-bytes");
        let decoded = decode_frame(&body).unwrap();
        assert_eq!(decoded.metadata, b"meta");
        assert_eq!(decoded.archive, b"archive-bytes");

        // Empty payloads still frame.
        let empty = frame(b"", b"");
        let decoded = decode_frame(&empty).unwrap();
        assert!(decoded.metadata.is_empty() && decoded.archive.is_empty());

        // Truncated, oversized-length, trailing-slack, and too-short
        // bodies are all the same framing 400.
        let mut truncated = frame(b"meta", b"archive");
        truncated.pop();
        let mut oversized_len = frame(b"meta", b"archive");
        oversized_len[0] = 0xff; // metadata_len points past the body
        let cases: Vec<Vec<u8>> = vec![
            Vec::new(),
            vec![0u8; 7],
            truncated,
            [frame(b"m", b"a"), vec![0]].concat(),
            oversized_len,
        ];
        for bad in cases {
            assert_eq!(decode_frame(&bad), Err(BAD_FRAMING), "body: {bad:?}");
        }
    }

    #[test]
    fn decode_frame_enforces_the_body_cap() {
        // A body one byte over the cap; the frame lengths are irrelevant.
        let body = vec![0u8; MAX_BODY_BYTES + 1];
        assert_eq!(decode_frame(&body), Err(BODY_TOO_LARGE));
    }

    #[test]
    fn body_limit_is_the_longest_admissible_frame() {
        let cap = 16 * 1024 * 1024;
        let longest = frame(&vec![b'{'; MAX_METADATA_BYTES], &vec![0; cap]);
        assert_eq!(body_limit(cap as u64), longest.len());
        assert_eq!(body_limit(u64::MAX), MAX_BODY_BYTES);
    }

    #[test]
    fn decode_frame_enforces_the_metadata_cap() {
        let at_cap = frame(&vec![b'{'; MAX_METADATA_BYTES], b"zip");
        assert_eq!(decode_frame(&at_cap).unwrap().archive, b"zip");
        let over = frame(&vec![b'{'; MAX_METADATA_BYTES + 1], b"zip");
        assert_eq!(decode_frame(&over), Err(METADATA_TOO_LARGE));
    }

    #[test]
    fn validate_metadata_accepts_the_canonical_document() {
        let body = metadata_json("fmtlib", "fmt", "10.2.1");
        let parsed = validate_metadata("fmtlib", "fmt", "10.2.1", REV, body.as_bytes()).unwrap();
        assert_eq!(parsed.name, "fmtlib/fmt");
        assert_eq!(parsed.checksum, "sha256:aa");
        assert!(parsed.dependencies.is_empty());
    }

    #[test]
    fn validate_metadata_accepts_optional_blocks() {
        let body = r#"{
  "schema": 1,
  "name": "fmtlib/fmt",
  "version": "1.0.0",
  "dependencies": {"madler/zlib": "^1.3", "acme/rich": {"version": "^2", "optional": true}},
  "dev-dependencies": {"catchorg/catch2": "^3"},
  "build-dependencies": {"acme/gen": {"version": "^1", "features": ["fast"]}},
  "features": {"default": [], "features": {}},
  "profiles": {},
  "toolchain": {},
  "build": {},
  "compiler_wrapper": {"kind": "use", "wrapper": "ccache"},
  "language": {"cxx-standard": "c++20"},
  "standards": {"targets": {"fmt": {"interface": {"c++": {"min": "c++17"}}}}},
  "links": {"fmt": "fmt"},
  "license": "Apache-2.0 AND (GPL-3.0-or-later WITH GCC-exception-3.1)",
  "description": "Format text in C++",
  "repository": "https://example.org/fmt",
  "homepage": "https://example.org/",
  "documentation": "https://example.org/docs",
  "readme": "README.md",
  "license-file": "LICENSE",
  "keywords": ["c++", "text"],
  "build-script": "build.cpp",
  "yanked": false,
  "checksum": "sha256:bb",
  "source": {"type": "archive", "path": "../../archives/fmtlib/fmt/fmtlib-fmt-1.0.0-0011223344556677.zip", "format": "zip"}
}"#;
        let parsed = validate_metadata("fmtlib", "fmt", "1.0.0", REV, body.as_bytes()).unwrap();
        assert!(parsed.standards.is_some());
        assert!(parsed.features.is_some());
        assert_eq!(parsed.links["fmt"], "fmt");
        assert_eq!(
            parsed.license,
            "Apache-2.0 AND (GPL-3.0-or-later WITH GCC-exception-3.1)"
        );
        assert!(parsed.build_dependencies.contains_key("acme/gen"));
        assert_eq!(parsed.build_script.as_deref(), Some("build.cpp"));
    }

    /// A published package always declares a license: a document
    /// without one, with a blank one, or with one that is not a JSON
    /// string, is not the canonical shape.
    #[test]
    fn validate_metadata_requires_a_string_license() {
        let body = metadata_json("fmtlib", "fmt", "10.2.1");
        for replacement in [
            "",
            r#""license": null,"#,
            r#""license": ["MIT"],"#,
            r#""license": "","#,
            r#""license": " \t","#,
        ] {
            let altered = body.replace(r#""license": "MIT","#, replacement);
            assert_ne!(altered, body);
            assert_eq!(
                validate_metadata("fmtlib", "fmt", "10.2.1", REV, altered.as_bytes()).unwrap_err(),
                METADATA_NOT_CANONICAL,
                "{replacement:?}"
            );
        }
    }

    #[test]
    fn target_names_mirror_the_client_grammar() {
        for name in [
            "z",
            "Tool",
            "tool.v2",
            "lib1",
            "COM0",
            "lpt0.a",
            "con-x",
            "console",
            "x.nul",
            "z.",
            "a.b.",
            "nul",
            "Con.txt",
            "LPT9.a",
            "aux.tar.gz",
            ".",
            "..",
            ".z",
            "-z",
            "a b",
            "a/b",
            "a\\b",
            "",
            "é",
        ] {
            assert_eq!(
                is_valid_target_name(name),
                cabin_core::TargetName::new(name).is_ok(),
                "{name:?}"
            );
        }
    }

    #[test]
    fn validate_metadata_rejects_malformed_links() {
        // The grammar cases keep an empty `standards` table: their
        // errors fire before the cross-table row check runs.
        const NO_ROWS: &str = r#"{"targets": {}}"#;
        let body_with = |standards: &str, links: &str| {
            format!(
                r#"{{
  "schema": 1,
  "name": "fmtlib/fmt",
  "version": "1.0.0",
  "dependencies": {{}},
  "standards": {standards},
  "links": {links},
  "license": "MIT",
  "yanked": false,
  "checksum": "sha256:bb",
  "source": {{"type": "archive", "path": "../../archives/fmtlib/fmt/fmtlib-fmt-1.0.0-0011223344556677.zip", "format": "zip"}}
}}"#
            )
        };
        for (label, standards, links, expected) in [
            ("bad key", NO_ROWS, r#"{"..": "z"}"#, INVALID_LINKS),
            ("leading dash key", NO_ROWS, r#"{"-z": "z"}"#, INVALID_LINKS),
            ("trailing dot key", NO_ROWS, r#"{"z.": "z"}"#, INVALID_LINKS),
            ("device key", NO_ROWS, r#"{"nul": "z"}"#, INVALID_LINKS),
            (
                "device stem key",
                NO_ROWS,
                r#"{"Con.txt": "z"}"#,
                INVALID_LINKS,
            ),
            (
                "keys one letter case apart",
                NO_ROWS,
                r#"{"Z": "y", "z": "z"}"#,
                INVALID_LINKS,
            ),
            ("empty identity", NO_ROWS, r#"{"z": ""}"#, INVALID_LINKS),
            (
                "identity with space",
                NO_ROWS,
                r#"{"z": "lib z"}"#,
                INVALID_LINKS,
            ),
            ("non-string identity", NO_ROWS, r#"{"z": 1}"#, INVALID_LINKS),
            (
                "duplicate identity",
                NO_ROWS,
                r#"{"a": "z", "b": "z"}"#,
                INVALID_LINKS,
            ),
            ("explicit null", NO_ROWS, "null", METADATA_NOT_CANONICAL),
            ("explicit empty map", NO_ROWS, "{}", METADATA_NOT_CANONICAL),
            (
                "no standards row",
                NO_ROWS,
                r#"{"z": "z"}"#,
                LINKS_TARGET_NOT_LIBRARY,
            ),
            (
                "header-only claimant",
                r#"{"targets": {"z": {"header-only": true}}}"#,
                r#"{"z": "z"}"#,
                LINKS_TARGET_NOT_LIBRARY,
            ),
            // Structurally valid but not name-sorted: not the
            // canonical rendering, which the read plane serves
            // verbatim.
            (
                "unsorted targets",
                r#"{"targets": {"png": {}, "z": {}}}"#,
                r#"{"z": "z", "png": "png"}"#,
                LINKS_NOT_SORTED,
            ),
        ] {
            let err = validate_metadata(
                "fmtlib",
                "fmt",
                "1.0.0",
                REV,
                body_with(standards, links).as_bytes(),
            )
            .unwrap_err();
            assert_eq!(err, expected, "case: {label}");
        }
        let ok = validate_metadata(
            "fmtlib",
            "fmt",
            "1.0.0",
            REV,
            body_with(
                r#"{"targets": {"z": {}, "png": {}}}"#,
                r#"{"png": "png", "z": "z"}"#,
            )
            .as_bytes(),
        );
        assert!(ok.is_ok(), "distinct valid claims must pass: {ok:?}");
    }

    fn upstream_metadata_json(upstream: &str) -> String {
        format!(
            r#"{{
  "schema": 1,
  "name": "cabin-ports/fmt",
  "version": "1.0.0",
  "dependencies": {{}},
  "upstream": {upstream},
  "license": "MIT",
  "yanked": false,
  "checksum": "sha256:aa",
  "source": {{
    "type": "recipe",
    "path": "../../archives/cabin-ports/fmt/cabin-ports-fmt-1.0.0-{REV}.zip",
    "format": "zip"
  }}
}}"#
        )
    }

    const UPSTREAM_SHA: &str = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";

    /// A recipe is what declares `upstream`, and only the ports scope
    /// publishes one; any scope publishes an ordinary source archive.
    #[test]
    fn a_recipe_declares_upstream_and_belongs_to_the_ports_scope() {
        let upstream = format!(
            r#""upstream": {{
    "url": "https://example.com/fmt-1.0.0.tar.gz",
    "checksum": "sha256:{UPSTREAM_SHA}",
    "format": "tar.gz"
  }},
  "#
        );
        let admit = |scope: &str, upstream: &str, kind: &str| {
            let body = format!(
                r#"{{
  "schema": 1,
  "name": "{scope}/fmt",
  "version": "1.0.0",
  "dependencies": {{}},
  {upstream}"license": "MIT",
  "yanked": false,
  "checksum": "sha256:aa",
  "source": {{
    "type": "{kind}",
    "path": "../../archives/{scope}/fmt/{scope}-fmt-1.0.0-{REV}.zip",
    "format": "zip"
  }}
}}"#
            );
            validate_metadata(scope, "fmt", "1.0.0", REV, body.as_bytes()).map(|_| ())
        };
        assert_eq!(admit("cabin-ports", &upstream, "recipe"), Ok(()));
        for scope in ["cabin-ports", "fmtlib"] {
            assert_eq!(admit(scope, "", "archive"), Ok(()));
        }
        for (scope, upstream, kind) in [
            ("fmtlib", upstream.as_str(), "recipe"),
            ("fmtlib", "", "recipe"),
            ("cabin-ports", "", "recipe"),
            ("cabin-ports", upstream.as_str(), "archive"),
            ("fmtlib", upstream.as_str(), "archive"),
        ] {
            assert_eq!(
                admit(scope, upstream, kind),
                Err(RECIPE_MISMATCH),
                "{scope} {kind} {upstream}"
            );
        }
    }

    #[test]
    fn validate_metadata_accepts_upstream_provenance() {
        let body = upstream_metadata_json(&format!(
            r#"{{
    "url": "https://example.com/fmt-1.0.0.tar.gz",
    "checksum": "sha256:{UPSTREAM_SHA}",
    "format": "tar.gz",
    "strip-prefix": "fmt-1.0.0",
    "copy": [{{"from": "support/config.h.in", "to": "config.h"}}]
  }}"#
        ));
        let parsed =
            validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap();
        let upstream = parsed.upstream.expect("upstream parsed");
        assert_eq!(upstream.url, "https://example.com/fmt-1.0.0.tar.gz");
        assert_eq!(upstream.strip_prefix.as_deref(), Some("fmt-1.0.0"));
        assert_eq!(upstream.copy.len(), 1);
    }

    #[test]
    fn validate_metadata_accepts_minimal_upstream() {
        let body = upstream_metadata_json(&format!(
            r#"{{"url": "https://example.com/fmt.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip"}}"#
        ));
        validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap();
    }

    #[test]
    fn validate_metadata_rejects_bad_upstream_urls() {
        for url in [
            "http://example.com/fmt.tar.gz",
            "https://user@example.com/fmt.tar.gz",
            "https://user:pw@example.com/fmt.tar.gz",
            "https:///fmt.tar.gz",
            "ftp://example.com/fmt.tar.gz",
        ] {
            let body = upstream_metadata_json(&format!(
                r#"{{"url": "{url}", "checksum": "sha256:{UPSTREAM_SHA}", "format": "tar.gz"}}"#
            ));
            assert_eq!(
                validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
                INVALID_UPSTREAM_URL,
                "url: {url}"
            );
        }
    }

    #[test]
    fn validate_metadata_rejects_bad_upstream_checksums() {
        for checksum in [
            // A bare digest - the pre-rename spelling - names no
            // algorithm.
            UPSTREAM_SHA,
            "sha256:aa",
            "sha512:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23",
            "sha256:9A93B2B7DFDAC77CEBA5A558A580E74667DD6FEDE4585B91EEFB60F03B72DF23",
        ] {
            let body = upstream_metadata_json(&format!(
                r#"{{"url": "https://example.com/a.zip", "checksum": "{checksum}", "format": "zip"}}"#
            ));
            assert_eq!(
                validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
                INVALID_UPSTREAM_CHECKSUM,
                "checksum: {checksum}"
            );
        }
    }

    #[test]
    fn validate_metadata_rejects_unsupported_upstream_formats() {
        for format in ["tar.xz", "7z", ""] {
            let body = upstream_metadata_json(&format!(
                r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "{format}"}}"#
            ));
            assert_eq!(
                validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
                UNSUPPORTED_UPSTREAM_FORMAT,
                "format: {format}"
            );
        }
    }

    #[test]
    fn validate_metadata_rejects_bad_upstream_strip_prefixes() {
        // `a\\b` is the JSON-escaped spelling of a literal `a\b`.
        let overlong = "a".repeat(255);
        for prefix in ["", ".", "..", "a/b", r"a\\b", overlong.as_str()] {
            let body = upstream_metadata_json(&format!(
                r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "strip-prefix": "{prefix}"}}"#
            ));
            assert_eq!(
                validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
                INVALID_UPSTREAM_STRIP_PREFIX,
                "prefix: {prefix}"
            );
        }
    }

    #[test]
    fn validate_metadata_rejects_escaping_upstream_copy_paths() {
        for (from, to) in [
            ("../secret", "a"),
            ("a", "/etc/a"),
            ("", "a"),
            ("a/../../b", "a"),
        ] {
            let body = upstream_metadata_json(&format!(
                r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "copy": [{{"from": "{from}", "to": "{to}"}}]}}"#
            ));
            assert_eq!(
                validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
                INVALID_UPSTREAM_COPY_PATH,
                "copy: {from} -> {to}"
            );
        }
    }

    #[test]
    fn validate_metadata_rejects_noncanonical_and_self_copy_paths() {
        for (from, to) in [
            ("./a", "b"),
            ("a", "./b"),
            (r"a\\b", "b"),
            ("a//b", "b"),
            ("a", "a"),
            ("README", "readme"),
        ] {
            let body = upstream_metadata_json(&format!(
                r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "copy": [{{"from": "{from}", "to": "{to}"}}]}}"#
            ));
            assert_eq!(
                validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
                INVALID_UPSTREAM_COPY_PATH,
                "copy: {from} -> {to}"
            );
        }
    }

    #[test]
    fn validate_metadata_rejects_overlong_upstream_copy_paths() {
        for path in [
            "a".repeat(256),
            format!("{}/{}", "d".repeat(200), "f".repeat(60)),
        ] {
            let body = upstream_metadata_json(&format!(
                r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "copy": [{{"from": "{path}", "to": "b"}}]}}"#
            ));
            assert_eq!(
                validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
                INVALID_UPSTREAM_COPY_PATH,
                "path len {}",
                path.len()
            );
        }
    }

    #[test]
    fn validate_metadata_rejects_overlong_upstream_urls() {
        let url = format!("https://example.com/{}", "a".repeat(2048));
        let body = upstream_metadata_json(&format!(
            r#"{{"url": "{url}", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip"}}"#
        ));
        assert_eq!(
            validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
            INVALID_UPSTREAM_URL
        );
    }

    #[test]
    fn validate_metadata_rejects_copy_source_overlong_under_prefix() {
        let prefix = "p".repeat(200);
        let from = "f".repeat(60);
        let body = upstream_metadata_json(&format!(
            r#"{{"url": "https://example.com/a.tar.gz", "checksum": "sha256:{UPSTREAM_SHA}", "format": "tar.gz", "strip-prefix": "{prefix}", "copy": [{{"from": "{from}", "to": "b"}}]}}"#
        ));
        assert_eq!(
            validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
            INVALID_UPSTREAM_COPY_PATH
        );
    }

    #[test]
    fn validate_metadata_rejects_case_colliding_copy_steps() {
        for copies in [
            r#"[{"from": "a", "to": "README"}, {"from": "b", "to": "readme"}]"#,
            r#"[{"from": "README", "to": "a"}, {"from": "readme", "to": "b"}]"#,
            r#"[{"from": "a", "to": "generated"}, {"from": "b", "to": "generated/config.h"}]"#,
            r#"[{"from": "a", "to": "generated/config.h"}, {"from": "b", "to": "generated"}]"#,
        ] {
            let body = upstream_metadata_json(&format!(
                r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "copy": {copies}}}"#
            ));
            assert_eq!(
                validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
                INVALID_UPSTREAM_COPY_PATH,
                "copies: {copies}"
            );
        }
    }

    #[test]
    fn validate_metadata_rejects_too_many_upstream_copies() {
        let steps: Vec<String> = (0..=MAX_UPSTREAM_COPY_STEPS)
            .map(|i| format!(r#"{{"from": "src/{i}.h", "to": "{i}.h"}}"#))
            .collect();
        let body = upstream_metadata_json(&format!(
            r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "copy": [{copies}]}}"#,
            copies = steps.join(",")
        ));
        assert_eq!(
            validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
            TOO_MANY_UPSTREAM_COPIES
        );
    }

    #[test]
    fn validate_metadata_gates_upstream_copy_fill_tables() {
        let admit = |fill: &str| {
            let body = upstream_metadata_json(&format!(
                r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "copy": [{{"from": "v.h.in", "to": "v.h", "fill": {fill}}}]}}"#
            ));
            validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).map(|_| ())
        };
        let at_caps = (0..MAX_UPSTREAM_FILL_KEYS)
            .map(|i| {
                format!(
                    r#""_{i:0>63}": "{}""#,
                    "v".repeat(MAX_UPSTREAM_FILL_VALUE_BYTES)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        for fill in [
            r#"{"HAVE_X": true, "V_1": "1.0", "_off": false}"#,
            &format!("{{{at_caps}}}"),
        ] {
            assert_eq!(admit(fill), Ok(()), "{fill}");
        }
        let too_many = (0..=MAX_UPSTREAM_FILL_KEYS)
            .map(|i| format!(r#""K{i}": true"#))
            .collect::<Vec<_>>()
            .join(",");
        for fill in [
            "{}".to_owned(),
            format!("{{{too_many}}}"),
            r#"{"1A": true}"#.to_owned(),
            r#"{"A-B": true}"#.to_owned(),
            r#"{"": true}"#.to_owned(),
            format!(
                r#"{{"{}": true}}"#,
                "K".repeat(MAX_UPSTREAM_FILL_KEY_BYTES + 1)
            ),
            format!(
                r#"{{"V": "{}"}}"#,
                "v".repeat(MAX_UPSTREAM_FILL_VALUE_BYTES + 1)
            ),
            r#"{"V": "a\u0000b"}"#.to_owned(),
            r#"{"V": 1}"#.to_owned(),
            r#"{"V": null}"#.to_owned(),
            r#"{"V": ["1"]}"#.to_owned(),
            r#"{"Z": true, "A": "1"}"#.to_owned(),
        ] {
            assert_eq!(admit(&fill), Err(INVALID_UPSTREAM_FILL), "{fill}");
        }
        // Not a table at all: the generic non-canonical 400.
        assert_eq!(admit(r#""V""#), Err(METADATA_NOT_CANONICAL));
    }

    #[test]
    fn validate_metadata_accepts_upstream_patches() {
        let body = upstream_metadata_json(&format!(
            r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "patches": ["patches/0001-fix-msvc-build.patch"], "copy": [{{"from": "scripts/config.h.prebuilt", "to": "config.h"}}]}}"#
        ));
        let parsed =
            validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap();
        let upstream = parsed.upstream.expect("upstream block parsed");
        assert_eq!(upstream.patches, ["patches/0001-fix-msvc-build.patch"]);
    }

    #[test]
    fn validate_metadata_rejects_unsafe_upstream_patch_paths() {
        let overlong_component = "a".repeat(256);
        let overlong_path = format!("{}/{}", "d".repeat(200), "f".repeat(60));
        for patch in [
            "",
            "../escape.patch",
            "/abs.patch",
            "patches\\a.patch",
            "a/../b.patch",
            "./a.patch",
            "patches//a.patch",
            overlong_component.as_str(),
            overlong_path.as_str(),
        ] {
            let body = upstream_metadata_json(&format!(
                r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "patches": [{patch:?}]}}"#
            ));
            assert_eq!(
                validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
                INVALID_UPSTREAM_PATCH_PATH,
                "{patch:?}"
            );
        }
    }

    /// A name the two copies fold differently can be refused by one
    /// of the client and the registry and accepted by the other.
    #[test]
    fn collision_fold_mirrors_the_client() {
        for name in [
            "README",
            "stra\u{df}e",
            "\u{1e9e}",
            "\u{386}\u{301}\u{345}",
            "\u{17f}",
            "\u{3c2}",
            "\u{fb01}",
            "e\u{301}",
            "\u{130}",
            "a\u{345}\u{301}",
            "\u{df}\u{301}",
        ] {
            assert_eq!(
                collision_fold(name),
                cabin_core::upstream::collision_fold(name),
                "{name:?}"
            );
        }
    }

    #[test]
    fn validate_metadata_rejects_conflicting_upstream_patch_paths() {
        // Duplicate patches, patch-vs-copy collisions (byte-identical
        // or case-folded), nesting, and the root manifest are the
        // client's guaranteed-dead-end set, mirrored here.
        let cases = [
            r#""patches": ["patches/a.patch", "patches/a.patch"]"#,
            r#""patches": ["patches/a.patch", "Patches/A.PATCH"]"#,
            // Composed vs decomposed spelling of one name: the
            // collision fold is NFC-normalized like the client's.
            "\"patches\": [\"patches/\u{e9}toile.patch\", \"patches/e\u{301}toile.patch\"]",
            r#""patches": ["config.h"], "copy": [{"from": "scripts/config.h.prebuilt", "to": "config.h"}]"#,
            r#""patches": ["scripts"], "copy": [{"from": "scripts/config.h.prebuilt", "to": "config.h"}]"#,
            r#""patches": ["cabin.toml"]"#,
            r#""patches": ["patches", "patches/a.patch"]"#,
            r#""patches": ["patches/a.patch", "patches"]"#,
        ];
        for case in cases {
            let body = upstream_metadata_json(&format!(
                r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", {case}}}"#
            ));
            assert_eq!(
                validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
                INVALID_UPSTREAM_PATCH_PATH,
                "{case}"
            );
        }
    }

    #[test]
    fn validate_metadata_rejects_too_many_upstream_patches() {
        let entries: Vec<String> = (0..=MAX_UPSTREAM_PATCH_FILES)
            .map(|i| format!(r#""patches/{i}.patch""#))
            .collect();
        let body = upstream_metadata_json(&format!(
            r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "patches": [{patches}]}}"#,
            patches = entries.join(",")
        ));
        assert_eq!(
            validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
            TOO_MANY_UPSTREAM_PATCHES
        );
    }

    #[test]
    fn validate_metadata_accepts_upstream_empty_files() {
        let body = upstream_metadata_json(&format!(
            r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "patches": ["patches/0001-fix.patch"], "empty-files": ["cabin/config.h"], "copy": [{{"from": "scripts/config.h.prebuilt", "to": "config.h"}}]}}"#
        ));
        let parsed =
            validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap();
        let upstream = parsed.upstream.expect("upstream block parsed");
        assert_eq!(upstream.empty_files, ["cabin/config.h"]);
    }

    #[test]
    fn validate_metadata_rejects_bad_upstream_empty_files() {
        // Unsafe shapes and the client's guaranteed-dead-end conflicts:
        // another entry, a copy path, a patch file, the root manifest.
        let cases = [
            r#""empty-files": ["../config.h"]"#,
            r#""empty-files": ["cabin//config.h"]"#,
            r#""empty-files": ["a.h", "A.H"]"#,
            r#""empty-files": ["cabin", "cabin/config.h"]"#,
            r#""empty-files": ["config.h"], "copy": [{"from": "scripts/config.h.prebuilt", "to": "config.h"}]"#,
            r#""empty-files": ["scripts"], "copy": [{"from": "scripts/config.h.prebuilt", "to": "config.h"}]"#,
            r#""patches": ["patches/a.patch"], "empty-files": ["Patches/A.patch"]"#,
            r#""empty-files": ["cabin.toml"]"#,
        ];
        for case in cases {
            let body = upstream_metadata_json(&format!(
                r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", {case}}}"#
            ));
            assert_eq!(
                validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
                INVALID_UPSTREAM_EMPTY_FILE_PATH,
                "{case}"
            );
        }

        let body = |count: usize| {
            let entries: Vec<String> = (0..count).map(|i| format!(r#""{i}.h""#)).collect();
            upstream_metadata_json(&format!(
                r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "empty-files": [{entries}]}}"#,
                entries = entries.join(",")
            ))
        };
        assert!(
            validate_metadata(
                "cabin-ports",
                "fmt",
                "1.0.0",
                REV,
                body(MAX_UPSTREAM_EMPTY_FILES).as_bytes()
            )
            .is_ok()
        );
        assert_eq!(
            validate_metadata(
                "cabin-ports",
                "fmt",
                "1.0.0",
                REV,
                body(MAX_UPSTREAM_EMPTY_FILES + 1).as_bytes()
            )
            .unwrap_err(),
            TOO_MANY_UPSTREAM_EMPTY_FILES
        );
    }

    #[test]
    fn validate_metadata_rejects_unknown_upstream_fields() {
        // Unknown future syntax falls through deny_unknown_fields as
        // the generic non-canonical 400, mirroring the client parser.
        let body = upstream_metadata_json(&format!(
            r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "mirror": "x"}}"#
        ));
        assert_eq!(
            validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
            METADATA_NOT_CANONICAL
        );

        // The pre-rename `sha256` key is one of those unknown fields,
        // not a special case.
        let body = upstream_metadata_json(&format!(
            r#"{{"url": "https://example.com/a.zip", "checksum": "sha256:{UPSTREAM_SHA}", "format": "zip", "sha256": "{UPSTREAM_SHA}"}}"#
        ));
        assert_eq!(
            validate_metadata("cabin-ports", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
            METADATA_NOT_CANONICAL
        );
    }

    #[test]
    fn validate_metadata_rejects_unsupported_schemas() {
        // A schema the verification pipeline cannot judge would sit
        // pending forever; it must be a 400 at publish.
        for schema in ["0", "2"] {
            let body = metadata_json("fmtlib", "fmt", "10.2.1")
                .replace("\"schema\": 1,", &format!("\"schema\": {schema},"));
            assert_eq!(
                validate_metadata("fmtlib", "fmt", "10.2.1", REV, body.as_bytes()).unwrap_err(),
                UNSUPPORTED_SCHEMA,
                "schema: {schema}"
            );
        }
    }

    #[test]
    fn validate_metadata_rejects_unknown_fields_and_non_json() {
        assert_eq!(
            validate_metadata("fmtlib", "fmt", "1.0.0", REV, b"not json").unwrap_err(),
            METADATA_NOT_JSON,
        );
        let with_extra = metadata_json("fmtlib", "fmt", "1.0.0")
            .replace("\"schema\": 1,", "\"schema\": 1,\n  \"extra-key\": true,");
        assert_eq!(
            validate_metadata("fmtlib", "fmt", "1.0.0", REV, with_extra.as_bytes()).unwrap_err(),
            METADATA_NOT_CANONICAL,
        );
        for invalid in [
            r#""descriptions":"typo""#,
            r#""keywords":[1]"#,
            r#""readme":true"#,
        ] {
            let body =
                metadata_json("fmtlib", "fmt", "1.0.0").replacen('{', &format!("{{{invalid},"), 1);
            assert_eq!(
                validate_metadata("fmtlib", "fmt", "1.0.0", REV, body.as_bytes()).unwrap_err(),
                METADATA_NOT_CANONICAL,
            );
        }
        // Unknown fields inside `source` are rejected too.
        let with_extra = metadata_json("fmtlib", "fmt", "1.0.0").replace(
            "\"type\": \"archive\",",
            "\"type\": \"archive\",\n    \"mirror\": \"x\",",
        );
        assert_eq!(
            validate_metadata("fmtlib", "fmt", "1.0.0", REV, with_extra.as_bytes()).unwrap_err(),
            METADATA_NOT_CANONICAL,
        );
    }

    #[test]
    fn validate_metadata_requires_url_and_source_identity() {
        let body = metadata_json("fmtlib", "fmt", "10.2.1");
        // URL scope / name / version disagree with the document.
        assert_eq!(
            validate_metadata("other", "fmt", "10.2.1", REV, body.as_bytes()).unwrap_err(),
            IDENTITY_MISMATCH,
        );
        assert_eq!(
            validate_metadata("fmtlib", "other", "10.2.1", REV, body.as_bytes()).unwrap_err(),
            IDENTITY_MISMATCH,
        );
        assert_eq!(
            validate_metadata("fmtlib", "fmt", "9.0.0", REV, body.as_bytes()).unwrap_err(),
            IDENTITY_MISMATCH,
        );
        // A bare (unscoped) document name never matches the URL pair.
        let bare = body.replace("\"name\": \"fmtlib/fmt\"", "\"name\": \"fmt\"");
        assert_eq!(
            validate_metadata("fmtlib", "fmt", "10.2.1", REV, bare.as_bytes()).unwrap_err(),
            IDENTITY_MISMATCH,
        );
        // A source path pointing at some other artifact.
        let moved = body.replace(
            &format!("../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{REV}.zip"),
            "../elsewhere.zip",
        );
        assert_eq!(
            validate_metadata("fmtlib", "fmt", "10.2.1", REV, moved.as_bytes()).unwrap_err(),
            IDENTITY_MISMATCH,
        );
        // The pre-scopes source path shape (bare directory, bare
        // filename) is not the canonical path any more.
        let unscoped = body.replace(
            &format!("../../archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{REV}.zip"),
            &format!("../archives/fmt/fmt-10.2.1-{REV}.zip"),
        );
        assert_eq!(
            validate_metadata("fmtlib", "fmt", "10.2.1", REV, unscoped.as_bytes()).unwrap_err(),
            IDENTITY_MISMATCH,
        );
    }

    #[test]
    fn validate_metadata_enforces_name_version_and_yanked_rules() {
        for (scope, name, version, detail) in [
            ("fmtlib", "_fmt", "1.0.0", INVALID_NAME),
            ("fmtlib", "-fmt", "1.0.0", INVALID_NAME),
            ("fmtlib", "Fmt", "1.0.0", INVALID_NAME),
            ("-fmtlib", "fmt", "1.0.0", INVALID_NAME),
            ("fmt_lib", "fmt", "1.0.0", INVALID_NAME),
            ("Fmtlib", "fmt", "1.0.0", INVALID_NAME),
            ("fmtlib", "fmt", "01.0.0", INVALID_VERSION),
            ("fmtlib", "fmt", "1.0.0-", INVALID_VERSION),
        ] {
            // The document carries the same name / version as the URL,
            // so identity passes and the charset / SemVer checks fire.
            let body = metadata_json(scope, name, version);
            assert_eq!(
                validate_metadata(scope, name, version, REV, body.as_bytes()).unwrap_err(),
                detail,
                "scope: {scope}, name: {name}, version: {version}"
            );
        }
        let yanked = metadata_json("fmtlib", "fmt", "1.0.0")
            .replace("\"yanked\": false", "\"yanked\": true");
        assert_eq!(
            validate_metadata("fmtlib", "fmt", "1.0.0", REV, yanked.as_bytes()).unwrap_err(),
            YANKED_AT_PUBLISH,
        );
    }

    #[test]
    fn validate_metadata_refuses_an_identity_whose_archive_no_client_stores() {
        let check = |name: &str, version: &str| {
            let body = metadata_json("fmtlib", name, version);
            validate_metadata("fmtlib", name, version, REV, body.as_bytes()).map(|_| ())
        };
        let fits = "a".repeat(212);
        assert_eq!(
            crate::publication::archive_file_name("fmtlib", &fits, "1.0.10", REV).len(),
            crate::publication::MAX_FILE_NAME_BYTES
        );
        assert_eq!(check(&fits, "1.0.10"), Ok(()));
        assert_eq!(check(&"a".repeat(213), "1.0.10"), Err(IDENTITY_TOO_LONG));
        assert_eq!(
            check("fmt", &format!("1.0.0-{}", "a".repeat(250))),
            Err(IDENTITY_TOO_LONG)
        );
    }

    #[test]
    fn validate_metadata_rejects_reserved_package_names() {
        for name in ["con", "nul", "com1", "lpt9", "cabin", "std", "core"] {
            let body = metadata_json("fmtlib", name, "1.0.0");
            assert_eq!(
                validate_metadata("fmtlib", name, "1.0.0", REV, body.as_bytes()).unwrap_err(),
                RESERVED_NAME,
                "name: {name:?}"
            );
        }
        // Only the package part: a reserved scope cannot be claimed, so
        // no membership can exist there and publish never sees it - the
        // name check must not shadow that refusal path.
        let body = metadata_json("con", "fmt", "1.0.0");
        assert!(validate_metadata("con", "fmt", "1.0.0", REV, body.as_bytes()).is_ok());
        // Reserved stems match whole names, never prefixes.
        let body = metadata_json("fmtlib", "console", "1.0.0");
        assert!(validate_metadata("fmtlib", "console", "1.0.0", REV, body.as_bytes()).is_ok());
    }

    #[test]
    fn validate_metadata_requires_scoped_dependency_keys() {
        // Bare and malformed keys fail in both registry dependency
        // maps; the values never matter (they are stored verbatim).
        for key in [
            "fmt",
            "Fmtlib/fmt",
            "fmt.lib/fmt",
            "fmtlib/Fmt",
            "a//b",
            "fmtlib/",
            "/fmt",
            "fmtlib/nul",
            "con/fmt",
        ] {
            let with_dep = metadata_json("fmtlib", "fmt", "1.0.0").replace(
                "\"dependencies\": {}",
                &format!("\"dependencies\": {{\"{key}\": \"^1\"}}"),
            );
            assert_eq!(
                validate_metadata("fmtlib", "fmt", "1.0.0", REV, with_dep.as_bytes()).unwrap_err(),
                INVALID_DEPENDENCY_NAME,
                "dependencies key: {key:?}"
            );
            let with_dev_dep = metadata_json("fmtlib", "fmt", "1.0.0").replace(
                "\"dependencies\": {}",
                &format!("\"dependencies\": {{}},\n  \"dev-dependencies\": {{\"{key}\": \"^1\"}}"),
            );
            assert_eq!(
                validate_metadata("fmtlib", "fmt", "1.0.0", REV, with_dev_dep.as_bytes())
                    .unwrap_err(),
                INVALID_DEPENDENCY_NAME,
                "dev-dependencies key: {key:?}"
            );
            let with_build_dep = metadata_json("fmtlib", "fmt", "1.0.0").replace(
                "\"dependencies\": {}",
                &format!(
                    "\"dependencies\": {{}},\n  \"build-dependencies\": {{\"{key}\": \"^1\"}}"
                ),
            );
            assert_eq!(
                validate_metadata("fmtlib", "fmt", "1.0.0", REV, with_build_dep.as_bytes())
                    .unwrap_err(),
                INVALID_DEPENDENCY_NAME,
                "build-dependencies key: {key:?}"
            );
        }
        // Canonical scoped keys pass in both maps (the optional-blocks
        // test covers the rich-value shapes).
        let scoped = metadata_json("fmtlib", "fmt", "1.0.0").replace(
            "\"dependencies\": {}",
            r#""dependencies": {"madler/zlib": "^1"},
  "dev-dependencies": {"catchorg/catch2": "^3"}"#,
        );
        assert!(validate_metadata("fmtlib", "fmt", "1.0.0", REV, scoped.as_bytes()).is_ok());
        // The key of the removed system dependencies, which an older
        // Cabin still writes, is refused like any unknown one.
        let system = scoped.replace(
            r#""dev-dependencies": {"catchorg/catch2": "^3"}"#,
            r#""system-dependencies": {"openssl": {"version": ">=3"}}"#,
        );
        assert_eq!(
            validate_metadata("fmtlib", "fmt", "1.0.0", REV, system.as_bytes()).unwrap_err(),
            METADATA_NOT_CANONICAL
        );
        // The dev- and build-dependencies maps are typed for the key
        // check, so a non-object value is not canonical - and an
        // explicit `null` must not alias the omitted-when-empty form.
        for key in ["dev-dependencies", "build-dependencies"] {
            for value in ["[\"catch2\"]", "null"] {
                let non_object = metadata_json("fmtlib", "fmt", "1.0.0").replace(
                    "\"dependencies\": {}",
                    &format!("\"dependencies\": {{}},\n  \"{key}\": {value}"),
                );
                assert_eq!(
                    validate_metadata("fmtlib", "fmt", "1.0.0", REV, non_object.as_bytes())
                        .unwrap_err(),
                    METADATA_NOT_CANONICAL,
                    "{key}: {value}"
                );
            }
        }
    }

    #[test]
    fn validate_metadata_accepts_only_the_two_build_script_names() {
        let with = |value: &str| {
            metadata_json("fmtlib", "fmt", "1.0.0").replace(
                "\"dependencies\": {}",
                &format!("\"dependencies\": {{}},\n  \"build-script\": {value}"),
            )
        };
        let parsed = validate_metadata(
            "fmtlib",
            "fmt",
            "1.0.0",
            REV,
            with("\"build.c\"").as_bytes(),
        )
        .unwrap();
        assert_eq!(parsed.build_script.as_deref(), Some("build.c"));
        for value in ["\"build.sh\"", "\"src/build.c\"", "true", "[\"build.c\"]"] {
            assert_eq!(
                validate_metadata("fmtlib", "fmt", "1.0.0", REV, with(value).as_bytes())
                    .unwrap_err(),
                METADATA_NOT_CANONICAL,
                "value: {value}"
            );
        }
    }

    #[test]
    fn verify_checksum_requires_the_exact_sha256_claim() {
        let body = metadata_json("fmtlib", "fmt", "1.0.0").replace("sha256:aa", "sha256:0011");
        let parsed = validate_metadata("fmtlib", "fmt", "1.0.0", REV, body.as_bytes()).unwrap();
        assert_eq!(verify_checksum(&parsed, "sha256:0011"), Ok(()));
        assert_eq!(
            verify_checksum(&parsed, "sha256:0012"),
            Err(CHECKSUM_MISMATCH)
        );
        // A claim without the scheme prefix never matches the
        // canonical computed value.
        let body = metadata_json("fmtlib", "fmt", "1.0.0").replace("sha256:aa", "0011");
        let parsed = validate_metadata("fmtlib", "fmt", "1.0.0", REV, body.as_bytes()).unwrap();
        assert_eq!(
            verify_checksum(&parsed, "sha256:0011"),
            Err(CHECKSUM_MISMATCH)
        );
    }

    /// A minimal, spec-valid zip: one stored, zero-length entry named
    /// `a` (CRC and sizes all 0), a matching central-directory header,
    /// and a comment-less EOCD at `len - 22`.
    fn minimal_zip() -> Vec<u8> {
        fn push_u16(zip: &mut Vec<u8>, value: u16) {
            zip.extend_from_slice(&value.to_le_bytes());
        }
        fn push_u32(zip: &mut Vec<u8>, value: u32) {
            zip.extend_from_slice(&value.to_le_bytes());
        }
        let name = b"a";
        let name_len = u16::try_from(name.len()).unwrap();
        let mut zip = Vec::new();

        // Local file header.
        zip.extend_from_slice(b"PK\x03\x04");
        push_u16(&mut zip, 20); // version needed
        push_u16(&mut zip, 0); // general-purpose flags
        push_u16(&mut zip, 0); // method: store
        push_u16(&mut zip, 0); // mod time
        push_u16(&mut zip, 0x21); // mod date: 1980-01-01
        push_u32(&mut zip, 0); // crc32
        push_u32(&mut zip, 0); // compressed size
        push_u32(&mut zip, 0); // uncompressed size
        push_u16(&mut zip, name_len);
        push_u16(&mut zip, 0); // extra length
        zip.extend_from_slice(name);
        let cd_offset = u32::try_from(zip.len()).unwrap();

        // Central directory header mirroring the local one.
        zip.extend_from_slice(b"PK\x01\x02");
        push_u16(&mut zip, 20); // version made by
        push_u16(&mut zip, 20); // version needed
        push_u16(&mut zip, 0); // general-purpose flags
        push_u16(&mut zip, 0); // method
        push_u16(&mut zip, 0); // mod time
        push_u16(&mut zip, 0x21); // mod date
        push_u32(&mut zip, 0); // crc32
        push_u32(&mut zip, 0); // compressed size
        push_u32(&mut zip, 0); // uncompressed size
        push_u16(&mut zip, name_len);
        push_u16(&mut zip, 0); // extra length
        push_u16(&mut zip, 0); // comment length
        push_u16(&mut zip, 0); // disk number start
        push_u16(&mut zip, 0); // internal attrs
        push_u32(&mut zip, 0); // external attrs
        push_u32(&mut zip, 0); // local header offset
        zip.extend_from_slice(name);
        let cd_size = u32::try_from(zip.len()).unwrap() - cd_offset;

        // End of central directory record.
        zip.extend_from_slice(b"PK\x05\x06");
        push_u16(&mut zip, 0); // disk number
        push_u16(&mut zip, 0); // central-directory start disk
        push_u16(&mut zip, 1); // entries this disk
        push_u16(&mut zip, 1); // entries total
        push_u32(&mut zip, cd_size);
        push_u32(&mut zip, cd_offset);
        push_u16(&mut zip, 0); // comment length
        zip
    }

    #[test]
    fn sanity_check_zip_accepts_a_minimal_zip() {
        assert_eq!(sanity_check_zip(&minimal_zip()), Ok(()));
    }

    #[test]
    fn sanity_check_zip_rejects_non_profile_containers() {
        // Too short to hold an EOCD, with and without the local signature.
        assert_eq!(sanity_check_zip(b""), Err(NOT_ZIP));
        assert_eq!(sanity_check_zip(b"PK\x03\x04"), Err(NOT_ZIP));

        // A gzip member never opens with the local-file-header signature.
        let mut gzip = vec![0u8; 30];
        gzip[0] = 0x1f;
        gzip[1] = 0x8b;
        gzip[2] = 0x08;
        assert_eq!(sanity_check_zip(&gzip), Err(NOT_ZIP));

        // A genuinely valid zip carrying a one-byte EOCD comment: the
        // profile forbids comments, and the EOCD no longer sits at
        // `len - 22`, so the fixed-offset read misses the signature.
        let mut commented = minimal_zip();
        let len = commented.len();
        commented[len - 2] = 1; // EOCD comment length
        commented.push(b'!');
        assert_eq!(sanity_check_zip(&commented), Err(NOT_ZIP));

        // A central-directory offset that no longer tiles the file.
        let mut bad_layout = minimal_zip();
        let len = bad_layout.len();
        bad_layout[len - 6] = bad_layout[len - 6].wrapping_add(1);
        assert_eq!(sanity_check_zip(&bad_layout), Err(NOT_ZIP));
    }
}
