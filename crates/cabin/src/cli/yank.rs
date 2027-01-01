//! `cabin yank`: set or clear a published version's yanked flag on a
//! remote registry (`-Z remote-registry`).
//!
//! Yanking only flips the `yanked` marker in the per-package index
//! document: the version disappears from *new* resolution (the
//! resolver skips a yanked version no lockfile pins).  Yanking alone
//! does not block downloads of pinned revisions.  The registry
//! resolves from `--index-url`, else the `[registry] index-url`
//! config setting - never the default registry: a mutation must not
//! target a registry the user did not name.  The request goes to the
//! API origin the registry's `config.json` declares, through
//! `cabin-registry-api`.

use anyhow::{Result, bail};
use clap::Args;

use cabin_core::{ExperimentalFeature, ExperimentalFeatures, PackageName};

use crate::cli::term_verbosity::Reporter;

#[derive(Debug, Args)]
pub(crate) struct YankArgs {
    /// Package to yank, as `<scope>/<name>@<version>` with an exact
    /// `SemVer` version (no ranges).
    #[arg(value_name = "SPEC")]
    pub spec: String,

    /// Un-yank: clear the version's yanked flag instead of setting it.
    #[arg(long)]
    pub undo: bool,

    /// Sparse HTTP index URL of the registry.  Falls back to the
    /// `[registry] index-url` config setting.
    #[arg(long, value_name = "URL")]
    pub index_url: Option<String>,
}

pub(crate) fn yank(
    args: &YankArgs,
    reporter: Reporter,
    features: &ExperimentalFeatures,
) -> Result<()> {
    if !features.is_enabled(ExperimentalFeature::RemoteRegistry) {
        bail!(cabin_core::registry::remote_registry_command_error(
            "cabin yank"
        ));
    }
    // As in `add::parse_dep_spec`; no exact version has a `*` either.
    let (name, version) = parse_spec(&args.spec)
        .or_else(|_| parse_spec(&cabin_core::hide_credentials_in_value(&args.spec)))?;
    // Registry packages are always `<scope>/<name>`: fail a bare name
    // here, before credentials, config.json reads, or the API call.
    if !name.is_scoped() {
        bail!(
            "registry packages must be named `<scope>/<name>`, but `{}` is a bare name; yank the \
             package under its full scoped name, e.g. `<scope>/{}@{version}`",
            name.as_str(),
            name.as_str()
        );
    }
    let registry = crate::cli::login::effective_registry_index_url(
        args.index_url.as_deref(),
        "cabin yank",
        "yanked state lives in the remote registry's index",
        false,
        reporter,
    )?;
    if crate::cli::config::effective_offline(false)? {
        bail!(
            "`CABIN_NET_OFFLINE` forbids network access, but `cabin yank` needs it to reach the \
             registry `{}`",
            registry.url
        );
    }

    // The credential serves the API call alone; `config.json` is
    // read without one.  Not the
    // trusted-publishing exchange (`cli::trustpub`): the registry
    // mints exchanged tokens with only the `publish` scope, so an
    // auto-exchange here would trade a working stored yank credential
    // for a token the yank route must refuse.
    let origin = cabin_credentials::normalize_origin(&registry.url)?;
    let eligible = crate::cli::login::env_token_eligible(&origin, registry.user_chosen)?;
    let lookup = cabin_credentials::lookup_token(&origin, eligible)?;
    if let Some(warning) = lookup.warning {
        reporter.warning(format_args!("{warning}"));
    }
    let (mut token, mut minted_for) = (lookup.token, lookup.api_url);
    if token.is_none() {
        // No stored credential (or an expired session): an
        // interactive terminal is offered the login flow inline (for
        // a user-chosen registry only); otherwise an expired session
        // fails with its cause and a truly absent credential proceeds
        // tokenless into the server's own `authentication required`
        // answer.
        if lookup.expired_at.is_none() {
            crate::cli::login::warn_if_env_token_withheld(
                &registry.url,
                &origin,
                eligible,
                reporter,
            );
        }
        if let Some(session) = crate::cli::login::offer_interactive_login(
            &registry,
            &origin,
            lookup.expired_at.as_deref(),
            reporter,
        )? {
            (token, minted_for) = (Some(session.token), Some(session.api_url));
        }
    }
    let index =
        cabin_index_http::HttpIndex::open(&registry.url, cabin_index_http::HttpClient::new())?;
    let Some(api) = index.api_for(minted_for.as_deref())? else {
        bail!(
            "registry `{origin}` does not declare an `api` URL in its config.json; yanking needs \
             one to locate the registry API origin"
        );
    };
    reporter.verbose(format_args!(
        "cabin: registry api = {}",
        cabin_core::escape_control_chars(api)
    ));

    let api_client = cabin_registry_api::RegistryApi::new(api, token)?;
    api_client.set_yanked(name.as_str(), &version, !args.undo)?;
    // The route is idempotent (a 200 whether or not the state
    // changed), so the report states the resulting state - correct
    // for a fresh yank and for a no-op alike.
    let state = if args.undo {
        "no longer yanked"
    } else {
        "now yanked"
    };
    outln!("{}@{version} is {state}", name.as_str())?;
    Ok(())
}

/// Parse the strict `<name>@<version>` spec: a valid package name and
/// an exact `SemVer` version.  Ranges, requirements, and a missing
/// version are rejected.
fn parse_spec(spec: &str) -> Result<(PackageName, semver::Version)> {
    let Some((name, version)) = spec.split_once('@') else {
        bail!(
            "invalid package spec `{spec}`: expected `<name>@<version>` with an exact SemVer \
             version, e.g. `fmtlib/fmt@10.2.1`"
        );
    };
    let name = PackageName::new(name)
        .map_err(|err| anyhow::anyhow!("invalid package spec `{spec}`: {err}"))?;
    let version = semver::Version::parse(version).map_err(|err| {
        anyhow::anyhow!(
            "invalid package spec `{spec}`: `{version}` is not an exact SemVer version ({err}); \
             version ranges are not accepted"
        )
    })?;
    Ok((name, version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_spec_accepts_exact_versions() {
        let (name, version) = parse_spec("fmt@10.2.1").unwrap();
        assert_eq!(name.as_str(), "fmt");
        assert_eq!(version, semver::Version::new(10, 2, 1));

        let (name, version) = parse_spec("my-lib@0.1.0-alpha.1").unwrap();
        assert_eq!(name.as_str(), "my-lib");
        assert_eq!(version.to_string(), "0.1.0-alpha.1");

        // A scoped name's `/` sits before the `@`, so the split is
        // unambiguous.
        let (name, version) = parse_spec("fmtlib/fmt@10.2.1").unwrap();
        assert_eq!(name.as_str(), "fmtlib/fmt");
        assert_eq!(version, semver::Version::new(10, 2, 1));
    }

    #[test]
    fn parse_spec_rejects_missing_or_inexact_versions() {
        for (spec, expected) in [
            ("fmt", "expected `<name>@<version>`"),
            ("fmt@", "is not an exact SemVer version"),
            ("fmt@banana", "is not an exact SemVer version"),
            ("fmt@^10.2.1", "is not an exact SemVer version"),
            ("fmt@10.2", "is not an exact SemVer version"),
            ("@10.2.1", "package name must not be empty"),
            ("../evil@10.2.1", "invalid package spec"),
        ] {
            let message = parse_spec(spec).unwrap_err().to_string();
            assert!(
                message.contains(expected) && message.contains("invalid package spec"),
                "{spec}: {message}"
            );
        }
    }
}
