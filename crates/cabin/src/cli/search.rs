//! `cabin search` - list the registry's packages whose name or
//! description contains a text.
//!
//! What matches, and in which order, is the registry's answer; the
//! bounds of the limit are clap's, and which index is asked is
//! `cli::config`'s.  Outside Verus: the text is bounded after
//! `str::trim`, which vstd does not specify, and a contract for the
//! comparison alone would restate it; offline mode rests on the
//! environment; and the rest is text for a person.
//! `tests/cli/search.rs` covers them.

use anyhow::{Result, bail};
use cabin_core::{SourceLocator, escape_control_chars};
use cabin_index_http::search::{MAX_QUERY_CHARS, MAX_RESULTS};
use clap::Args;

use crate::cli::term_verbosity::Reporter;

#[derive(Debug, Args)]
pub(crate) struct SearchArgs {
    /// Text to look for in package names and descriptions.  Several
    /// words are one text, joined by single spaces.
    #[arg(value_name = "QUERY", required = true)]
    pub query: Vec<String>,

    /// The most packages to list, from 1 to 100.
    #[arg(
        long,
        value_name = "N",
        default_value_t = 10,
        value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_RESULTS)),
    )]
    pub limit: u32,

    /// Sparse HTTP index URL of the registry to search.  Overrides the
    /// `[registry]` config setting and the default registry.
    #[arg(long, value_name = "URL")]
    pub index_url: Option<String>,
}

pub(crate) fn search(args: &SearchArgs, reporter: Reporter) -> Result<()> {
    let query = args.query.join(" ");
    let query = query.trim();
    if query.is_empty() || query.chars().count() > MAX_QUERY_CHARS {
        bail!("the text to search for must have 1 to {MAX_QUERY_CHARS} characters");
    }
    if crate::cli::config::effective_offline(false)? {
        bail!("`cabin search` asks the registry, and `CABIN_NET_OFFLINE` forbids network access");
    }
    // As for `cabin yank`, a broken manifest or config file must not
    // stop a command that was given its registry.
    let config = if args.index_url.is_some() {
        cabin_config::EffectiveConfig::default()
    } else {
        crate::cli::login::effective_config_for_cwd()?
    };
    let source =
        crate::cli::config::resolve_index_source(None, args.index_url.as_deref(), &config)?;
    let source = source.unwrap_or_else(crate::cli::config::default_index_source);
    let (resolution, user_chosen) =
        crate::cli::config::resolve_index_locator(&source, &config, false)?;
    let url = match resolution.resolved {
        SourceLocator::IndexUrl { url } => url,
        SourceLocator::IndexPath { path } => {
            bail!("the index at `{path}` is a local directory, which has no search")
        }
    };
    let client = crate::cli::resolve::http_client(&url, user_chosen, None, reporter)?;
    let index = cabin_index_http::HttpIndex::open(&url, client.clone())?;
    let Some(found) = index.search(&client, query, args.limit)? else {
        bail!("the registry at `{url}` has no search");
    };

    let rows: Vec<(String, Option<&str>)> = found
        .packages
        .iter()
        .take(args.limit as usize)
        .map(|hit| {
            (
                format!("\"{}\" = \"{}\"", hit.name.as_str(), hit.version),
                hit.description.as_deref(),
            )
        })
        .collect();
    // Bounded, since the registry chooses the names: one long row should
    // not push the others apart, and a width over `u16::MAX` panics.
    let width = rows.iter().map(|(row, _)| row.len()).max().unwrap_or(0);
    let width = width.min(60);
    for (row, description) in &rows {
        match description {
            Some(text) => outln!("{row:<width$}    # {}", escape_control_chars(text))?,
            None => outln!("{row}")?,
        }
    }
    let listed = rows.len() as u64;
    if found.total > listed {
        reporter.on_stderr().note(format_args!(
            "{listed} of {} matching packages listed; `--limit` takes up to {MAX_RESULTS}",
            found.total
        ));
    } else if listed == 0 {
        reporter
            .on_stderr()
            .note(format_args!("no package matches"));
    }
    Ok(())
}
