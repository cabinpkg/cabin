//! The R2 acquisition guard.
//!
//! Every billable R2 call the Worker makes must be admitted by the cost
//! governor before the call.  A guard cannot prove admission lexically,
//! so it pins the seam instead: every acquisition of an R2 bucket handle
//! (`env.bucket(...)` in any spelling) must sit in a function this
//! module's allowlist pins with its exact acquisition count, and a new site
//! fails CI until a reviewer confirms the governor admission and re-pins
//! it.  The generic accessors that could yield a `Bucket` without the
//! `bucket` token appearing at all are banned outright.
//!
//! Violations come out sorted by path, and the allowlist keys on the
//! reported path exactly, so a nested `src/x/src/glue/read.rs` does not
//! inherit `src/glue/read.rs`'s pins.
//!
//! ponytail: pins where handles are acquired, not that every use is
//! admitted - a new call inside an already-pinned function passes, and a
//! call assembled by a macro would pass.  It is a regression tripwire
//! that forces diff review at the seam; make it syntax-aware only if
//! that stops holding.

use std::path::Path;

use anyhow::Result;

use crate::lexical::blank_comments_and_strings;
use crate::source::{is_space, is_word, line_of, rust_sources};

/// Where this guard's pins live, for the diagnostics that tell a
/// reviewer to update them.
const PIN_SITE: &str = "crates/xtask-registry-guard/src/r2.rs";

/// (reported path) => \[(enclosing fn, sanctioned acquisition count)\].
///
/// `glue/read.rs`: the catalog route and search charge before calling
/// `stored_catalog`, the archive paths before each acquisition.
/// `store`'s head and put are admitted by its caller,
/// before the D1 admission.  The cron's reservation pass admits each
/// head before making it, and the download-log pass admits each list
/// and each read before making it.  The archive placement's caller admits the
/// head, the read, and the put of one placement before making it, and
/// the publish pass admits a read and a put for each document and
/// the configuration. The read is a HEAD for a package, a GET for
/// the catalog or configuration.
/// `web_glue`'s source viewer admits before every billable call.
const SANCTIONED: [(&str, &[(&str, usize)]); 6] = [
    (
        "src/glue/read.rs",
        &[
            ("artifact_response", 1),
            ("charged_blob_read", 1),
            ("stored_catalog", 1),
        ],
    ),
    ("src/glue/bearer/package.rs", &[("store", 1)]),
    ("src/glue/cron.rs", &[("settle_reservations", 1)]),
    ("src/glue/download_log.rs", &[("try_count_downloads", 1)]),
    (
        "src/glue/publication.rs",
        &[
            ("copy_archive", 2),
            ("publish_config", 1),
            ("put_document", 1),
        ],
    ),
    ("src/web_glue.rs", &[("package_source", 1)]),
];

/// The generic accessors that can produce a bucket handle without the
/// `bucket` token ever appearing.  Nothing in this Worker needs either.
/// (Reflection over the raw env object could still do it - that is
/// deliberate evasion, which is code review's job, not a tripwire's.)
const BANNED_ACCESSORS: [&str; 2] = ["get_binding", "unchecked_into"];

/// Every violation under `registry_dir`, as the diagnostic lines the
/// guard prints.  An empty result means the guard accepted the tree.
///
/// # Errors
///
/// Fails when `registry_dir/src` cannot be read.
pub fn check(registry_dir: &Path) -> Result<Vec<String>> {
    let mut violations = Vec::new();
    for source in rust_sources(&registry_dir.join("src"), "src")? {
        let blanked = blank_comments_and_strings(&std::fs::read(&source.path)?);
        violations.extend(scan(&blanked, &source.relative));
    }
    Ok(violations)
}

/// The violations in one blanked source file.
fn scan(source: &[u8], file: &str) -> Vec<String> {
    let sanctioned: &[(&str, usize)] = SANCTIONED
        .iter()
        .find(|(path, _)| *path == file)
        .map_or(&[], |(_, pins)| *pins);
    let functions = functions(source);
    let mut violations = Vec::new();
    let mut seen: Vec<(&str, usize)> = Vec::new();

    // Any spelling that can reach `Env::bucket` - `.bucket(`,
    // `::bucket(`, `r#bucket`, split across lines or comments. The word
    // boundary keeps `bucket_from_columns` out; requiring a following
    // `(` keeps field access (`auth.bucket`) out.
    for offset in method_calls(source, b"bucket", true) {
        // A closure inside a function attributes to that function; good
        // enough for a pin whose job is to force review, not to prove
        // admission.
        let enclosing = functions
            .iter()
            .rev()
            .find(|(at, _)| *at <= offset)
            .map_or("(no enclosing fn)", |(_, name)| name.as_str());
        let count = if let Some((_, count)) = seen.iter_mut().find(|(name, _)| *name == enclosing) {
            *count += 1;
            *count
        } else {
            seen.push((enclosing, 1));
            1
        };
        if pinned_count(sanctioned, enclosing).is_some_and(|pinned| count <= pinned) {
            continue;
        }
        violations.push(format!(
            "{file}:{}: unsanctioned R2 bucket acquisition in {enclosing} - \
             prove the governor admission and pin it in {PIN_SITE}",
            line_of(source, offset),
        ));
    }

    // A path-form method item (`Env::bucket` with no call parens) is an
    // alias that would launder every later acquisition past the scan
    // above, so creating one is itself a violation. The dotted form
    // needs no twin check: `env.bucket` without parens is not valid Rust
    // for a method value, and plain field access is another name.
    for offset in path_items(source, b"bucket") {
        violations.push(format!(
            "{file}:{}: R2 bucket method alias (path form without a call); \
             call it directly in a pinned function instead",
            line_of(source, offset),
        ));
    }

    // One pass over the source, not one per name, so the reports come
    // out in source order.
    for (offset, accessor) in banned_accessors(source) {
        violations.push(format!(
            "{file}:{}: {accessor} sidesteps the typed accessors \
             (an R2 handle without the bucket token); use the typed \
             Env method in a pinned function",
            line_of(source, offset),
        ));
    }

    // A pinned function that still exists but no longer acquires its
    // bucket means the seam moved; the pin must move with it or it stops
    // guarding. A pin whose function is gone entirely is left to the
    // review that removed the function.
    for (name, pinned) in sanctioned {
        let count = pinned_count(&seen, name).unwrap_or(0);
        // More than pinned was already reported.
        if functions.iter().any(|(_, defined)| defined == name) && count < *pinned {
            violations.push(format!(
                "{file}: {name} is pinned for {pinned} acquisition(s) but has {count}; \
                 update {PIN_SITE}",
            ));
        }
    }
    violations
}

fn pinned_count(pins: &[(&str, usize)], name: &str) -> Option<usize> {
    pins.iter()
        .find(|(pinned, _)| *pinned == name)
        .map(|(_, count)| *count)
}

/// Every `fn name` position, for attributing a call site to its nearest
/// preceding function.
fn functions(source: &[u8]) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    for at in 0..source.len() {
        if !source[at..].starts_with(b"fn") {
            continue;
        }
        if at > 0 && is_word(source[at - 1]) {
            continue;
        }
        let mut cursor = at + 2;
        let space = cursor;
        while source.get(cursor).is_some_and(|&byte| is_space(byte)) {
            cursor += 1;
        }
        if cursor == space {
            continue;
        }
        if source[cursor..].starts_with(b"r#") {
            cursor += 2;
        }
        let start = cursor;
        while source.get(cursor).is_some_and(|&byte| is_word(byte)) {
            cursor += 1;
        }
        if cursor == start {
            continue;
        }
        found.push((
            at,
            String::from_utf8_lossy(&source[start..cursor]).into_owned(),
        ));
    }
    found
}

/// Offsets of `.name(` / `::name(` spellings (`with_call`), or of the
/// path-form `::name` with no call parens.
fn method_calls(source: &[u8], name: &[u8], with_call: bool) -> Vec<usize> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < source.len() {
        let Some(after) = method_at(source, at, name, 1, with_call) else {
            at += 1;
            continue;
        };
        found.push(at);
        at = after;
    }
    found
}

fn path_items(source: &[u8], name: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut at = 0;
    while at + 1 < source.len() {
        if &source[at..at + 2] != b"::" {
            at += 1;
            continue;
        }
        let Some(after) = method_at(source, at, name, 2, false) else {
            at += 1;
            continue;
        };
        found.push(at);
        at = after;
    }
    found
}

/// One past `name` when it follows `source[at..at + separator]`
/// (optionally through `r#`) and is or is not followed by a call paren.
fn method_at(
    source: &[u8],
    at: usize,
    name: &[u8],
    separator: usize,
    with_call: bool,
) -> Option<usize> {
    if separator == 1 && source[at] != b'.' && source[at] != b':' {
        return None;
    }
    let mut cursor = at + separator;
    while source.get(cursor).is_some_and(|&byte| is_space(byte)) {
        cursor += 1;
    }
    if source[cursor..].starts_with(b"r#") {
        cursor += 2;
    }
    if !source[cursor..].starts_with(name) {
        return None;
    }
    let after = cursor + name.len();
    if source.get(after).is_some_and(|&byte| is_word(byte)) {
        return None;
    }
    let mut paren = after;
    while source.get(paren).is_some_and(|&byte| is_space(byte)) {
        paren += 1;
    }
    if (source.get(paren) == Some(&b'(')) != with_call {
        return None;
    }
    Some(after)
}

/// Every banned accessor, in source order, with or without a receiver.
///
/// The receiver is optional, so a longer identifier ending in one of the
/// names matches too. That false positive is accepted: this is the seam
/// where a bucket could appear without the `bucket` token.
fn banned_accessors(source: &[u8]) -> Vec<(usize, &'static str)> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < source.len() {
        let mut cursor = at;
        if source[cursor] == b'.' || source[cursor] == b':' {
            cursor += 1;
            while source.get(cursor).is_some_and(|&byte| is_space(byte)) {
                cursor += 1;
            }
        }
        if source[cursor..].starts_with(b"r#") {
            cursor += 2;
        }
        let matched = BANNED_ACCESSORS.into_iter().find(|accessor| {
            source[cursor..].starts_with(accessor.as_bytes())
                && !source
                    .get(cursor + accessor.len())
                    .is_some_and(|&byte| is_word(byte))
        });
        let Some(accessor) = matched else {
            at += 1;
            continue;
        };
        found.push((at, accessor));
        at = cursor + accessor.len();
    }
    found
}
