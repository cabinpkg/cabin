use super::{
    Context, PackageArgs, Path, PathBuf, PublishArgs, Reporter, ResolveFormat, Result,
    SinglePackage, absolutise, bail, resolve_invocation, select_single_package_manifest,
};

use cabin_core::{ExperimentalFeature, ExperimentalFeatures};

/// The directory `cabin package` and `cabin publish --dry-run` write
/// to.  A symlink at the default `dist` is refused; a `--output-dir` is
/// taken as named.
fn resolve_output_dir(chosen: Option<&Path>) -> Result<PathBuf> {
    let dir = chosen.unwrap_or_else(|| Path::new("dist"));
    let absolute =
        absolutise(dir).with_context(|| format!("failed to resolve {}", dir.display()))?;
    if chosen.is_none()
        && absolute
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink())
    {
        bail!(
            "refusing to write through symlink `{}`, the default output directory; remove it, \
             or name the directory with `--output-dir`",
            absolute.display()
        );
    }
    Ok(absolute)
}

/// Warn about files that git ignores, such as a `.env` or a key, when
/// the archive has them only because they lie in the package.
fn warn_about_ignored_files(
    reporter: Reporter,
    manifest_path: &Path,
    staged: &cabin_package::StagedPackage,
) {
    // The archive is of the directory that a symlinked manifest is in.
    let manifest = cabin_fs::canonicalize_or_input(manifest_path);
    let Some(root) = manifest.parent() else {
        return;
    };
    let ignored = cabin_source_discovery::ignored_by_git(root, &staged.unlisted_files);
    if ignored.is_empty() {
        return;
    }
    let shown = ignored[..ignored.len().min(5)].join(", ");
    let more = match ignored.len() {
        0..=5 => String::new(),
        n => format!(", and {} more", n - 5),
    };
    reporter.warning(format_args!(
        "the archive of `{} {}` holds files that git ignores: {shown}{more}; to choose what it \
         holds, list it in `include` of `[package]`",
        staged.name, staged.version
    ));
}

pub(super) fn package(args: &PackageArgs, reporter: Reporter) -> Result<()> {
    let invocation = resolve_invocation(args.manifest_path.as_deref())?;
    let selected = select_single_package_manifest(&invocation, args.package.as_deref(), "package")?;
    let output_dir = resolve_output_dir(args.output_dir.as_deref())?;
    let staged = cabin_package::stage_with_project(
        &selected.manifest_path,
        selected.resolved_project,
        Some(&output_dir),
        &selected.workspace_dependencies,
    )?;
    warn_about_ignored_files(reporter, &selected.manifest_path, &staged);
    let artifact = cabin_package::write_staged(&staged, &output_dir)?;
    emit_package_output(&artifact, args.format)?;
    Ok(())
}

/// Where one `cabin publish` invocation puts its batch.
enum PublishTarget {
    /// `--registry-dir`: a local file registry, validated or written.
    FileRegistry {
        dir: PathBuf,
        dry_run: bool,
    },
    /// `--dry-run` alone: the archive and metadata, written to a
    /// directory.
    Staging(PathBuf),
    Remote(crate::cli::login::EffectiveRegistryIndex),
}

pub(super) fn publish(
    args: &PublishArgs,
    reporter: Reporter,
    features: &ExperimentalFeatures,
    color: cabin_core::ColorChoice,
) -> Result<()> {
    // `--output-dir` belongs to the staging-only `dist/` flow and has
    // no meaning with `--registry-dir`.
    if args.output_dir.is_some() && args.registry_dir.is_some() {
        bail!("--output-dir is not compatible with --registry-dir; pick one");
    }
    // The `--index-url` flag is remote-publish surface: presence
    // without the feature is an error even on the dry-run path, which
    // uploads nothing - silently ignoring it would let the same command
    // line mean "stage locally" today and "upload" once the feature
    // stabilizes.
    if args.index_url.is_some() && !features.is_enabled(ExperimentalFeature::RemoteRegistry) {
        bail!(cabin_core::registry::remote_registry_command_error(
            "cabin publish --index-url"
        ));
    }

    let manifest_paths = match &args.manifest_path_file {
        Some(file) => {
            let list = std::fs::read_to_string(file)
                .with_context(|| format!("failed to read {}", file.display()))?;
            // Windows PowerShell 5.1 writes UTF-8 with a byte order mark.
            let paths: Vec<PathBuf> = list
                .strip_prefix('\u{feff}')
                .unwrap_or(&list)
                .lines()
                .filter(|line| !line.is_empty())
                .map(PathBuf::from)
                .collect();
            if paths.is_empty() {
                bail!("{} names no manifest path", file.display());
            }
            paths
        }
        None => args.manifest_path.clone(),
    };
    // Repeated `--manifest-path` names an explicit, ordered batch;
    // `--package` answers the different question "which member of THIS
    // workspace" and cannot combine with it.
    if manifest_paths.len() > 1 && args.package.is_some() {
        bail!(
            "repeated `--manifest-path` names an explicit batch of packages; `--package` is not \
             valid with it"
        );
    }
    // Resolve every named manifest up front, in the order given (the
    // flagless invocation keeps its current-directory resolution), so
    // a bad manifest anywhere in the batch fails before any work.
    let mut selections = Vec::new();
    if manifest_paths.is_empty() {
        selections.push(select_single_package_manifest(
            &resolve_invocation(None)?,
            args.package.as_deref(),
            "publish",
        )?);
    } else {
        for path in &manifest_paths {
            selections.push(select_single_package_manifest(
                &resolve_invocation(Some(path))?,
                args.package.as_deref(),
                "publish",
            )?);
        }
    }

    // Where the batch goes is settled before anything is staged or
    // built, so a refusal costs nothing.
    let target = match (args.registry_dir.as_deref(), args.dry_run) {
        (Some(registry_dir), dry_run) => PublishTarget::FileRegistry {
            dir: absolutise(registry_dir)
                .with_context(|| format!("failed to resolve {}", registry_dir.display()))?,
            dry_run,
        },
        (None, true) => PublishTarget::Staging(resolve_output_dir(args.output_dir.as_deref())?),
        (None, false) => {
            // `--output-dir` belongs to the dry-run staging flow.  A
            // non-dry-run invocation must not silently ignore it -
            // with a config-supplied `index-url` that would turn an
            // intended local staging run into a real remote publish.
            if args.output_dir.is_some() {
                return Err(cabin_publish::PublishError::DryRunRequired.into());
            }
            // Publishing without a local registry targets the
            // effective HTTP index source, when one is configured;
            // anything else keeps the file-registry error path.  One
            // invocation publishes to one registry: every package
            // resolves the config of the workspace root it is loaded
            // from, and the batch must agree
            // ([`effective_batch_index_url`]).
            let Some(index) = effective_batch_index_url(
                args.index_url.as_deref(),
                features.is_enabled(ExperimentalFeature::RemoteRegistry),
                &selections,
            )?
            else {
                if args.verified.is_some() {
                    bail!(
                        "`--verified` uploads to a remote registry, but none is configured: \
                         pass `--index-url <URL>`"
                    );
                }
                return Err(cabin_publish::PublishError::DryRunRequired.into());
            };
            if !features.is_enabled(ExperimentalFeature::RemoteRegistry) {
                bail!(cabin_core::registry::remote_registry_command_error(
                    "cabin publish --index-url"
                ));
            }
            if crate::cli::config::effective_offline(false)? {
                bail!(
                    "`CABIN_NET_OFFLINE` forbids network access, but publishing to the remote \
                     registry `{}` needs it",
                    index.url
                );
            }
            PublishTarget::Remote(index)
        }
    };
    let verified = args
        .verified
        .as_deref()
        .map(|path| cabin_publish::VerificationRecord::read(path).map(|record| (path, record)))
        .transpose()?;
    let ci = if args.record.is_some() || verified.is_some() {
        ci_run()?
    } else {
        None
    };

    // Stage the whole batch, then verify it, before the first write or
    // upload: a member that fails either publishes nothing of the
    // batch.  The context names the member a batch stopped on (lint
    // errors alone render only target names).
    let label = if args.dry_run {
        "dry-running"
    } else {
        "publishing"
    };
    let mut batch = Vec::new();
    let mut root_manifests = Vec::new();
    for selected in selections {
        let SinglePackage {
            manifest_path,
            root_manifest,
            resolved_project,
            workspace_dependencies,
        } = selected;
        let staged = cabin_publish::stage_for_publish(
            &manifest_path,
            resolved_project,
            match &target {
                PublishTarget::Staging(output_dir) => Some(output_dir),
                _ => None,
            },
            &workspace_dependencies,
        )
        .with_context(|| format!("{label} {}", manifest_path.display()))?;
        warn_about_ignored_files(reporter, &manifest_path, &staged);
        batch.push((staged, manifest_path));
        root_manifests.push(root_manifest);
    }
    // Verification resolves a version to its last candidate revision.
    let mut versions = std::collections::BTreeSet::new();
    if let Some((staged, _)) = batch
        .iter()
        .find(|(staged, _)| !versions.insert((&staged.name, &staged.version)))
    {
        bail!(
            "`{} {}` is in this publish twice",
            staged.name.as_str(),
            staged.version
        );
    }
    if let Some((tested, _)) = batch
        .iter()
        .find(|(staged, _)| args.consumer_tests.is_some() || staged.metadata.upstream.is_some())
    {
        if args.no_verify {
            bail!(
                "`{} {}` is a port: its consumer tests verify it, and `--no-verify` cannot skip them",
                tested.name.as_str(),
                tested.version
            );
        }
        // The tests run upstream code, which can read whatever this
        // process can, the credential an upload needs included.
        if matches!(target, PublishTarget::Remote(_)) && verified.is_none() {
            bail!(
                "the consumer tests of `{} {}` could read the credential that \
                 uploads it: verify it with `--dry-run --record <PATH>` where that \
                 credential is not, then upload it with `--verified <PATH>`",
                tested.name.as_str(),
                tested.version
            );
        }
    }
    let dependency_source =
        |root_manifest: &Path| -> Result<Option<crate::cli::config::ResolvedIndexSource>> {
            Ok(match &target {
                // A registry this publish creates has nothing to read.
                PublishTarget::FileRegistry { dir, .. } => dir
                    .join("config.json")
                    .is_file()
                    .then(|| super::publish_verify::file_registry(dir))
                    .transpose()?,
                PublishTarget::Staging(_) => Some(build_index_source(
                    args.index_url.as_deref(),
                    root_manifest,
                )?),
                PublishTarget::Remote(index) => Some(crate::cli::config::ResolvedIndexSource {
                    kind: crate::cli::config::IndexSourceKind::Url(index.url.clone()),
                    user_chosen: index.user_chosen,
                    from_project: false,
                }),
            })
        };
    let mut record = std::collections::BTreeMap::new();
    if let Some((path, verified)) = &verified {
        for ((staged, manifest_path), root_manifest) in batch.iter().zip(&root_manifests) {
            let package = verified_package(
                staged,
                manifest_path,
                args.consumer_tests.as_deref(),
                dependency_source(root_manifest)?.as_ref(),
            )?;
            verified
                .vouch_for(ci.as_ref(), &cabin_publish::record_key(staged), &package)
                .with_context(|| {
                    format!(
                        "checking {} against {}",
                        manifest_path.display(),
                        path.display()
                    )
                })?;
        }
    } else if !args.no_verify {
        // Trusted publishing mints the upload's token after this build,
        // whose length must not spend that token's lifetime.  The reads
        // of the build get a token of their own, revoked when dropped.
        let reads = match &target {
            PublishTarget::Remote(index)
                if batch
                    .iter()
                    .any(|(staged, _)| !staged.package.dependencies.is_empty()) =>
            {
                verification_token(index, reporter)?
            }
            _ => None,
        };
        let mut candidates = Vec::new();
        for ((staged, manifest_path), root_manifest) in batch.iter().zip(&root_manifests) {
            let dependencies = dependency_source(root_manifest)?;
            // What the verification starts from, which the code it runs
            // could change.
            if args.record.is_some() {
                record.insert(
                    cabin_publish::record_key(staged),
                    verified_package(
                        staged,
                        manifest_path,
                        args.consumer_tests.as_deref(),
                        dependencies.as_ref(),
                    )?,
                );
            }
            candidates.push((staged, manifest_path.as_path(), dependencies));
        }
        // The JSON report owns stdout.
        let reporter = match args.format {
            ResolveFormat::Human => reporter,
            ResolveFormat::Json => reporter.on_stderr(),
        };
        if args.fetch_first {
            let staged: Vec<_> = batch.iter().map(|(staged, _)| staged).collect();
            super::publish_verify::fetch_upstreams(&staged, reporter, color)?;
        }
        let verified = super::publish_verify::verify(
            &candidates,
            reads
                .as_ref()
                .map(crate::cli::trustpub::ExchangedToken::token),
            args.consumer_tests.as_deref(),
            args.test_timeout
                .map(|seconds| std::time::Duration::from_secs(seconds.get())),
            args.keep_going,
            reporter,
            color,
        )?;
        for ((staged, _), verified) in batch.iter().zip(verified) {
            if let Some(package) = record.get_mut(&cabin_publish::record_key(staged)) {
                package.built = Some(verified);
            }
        }
    }

    match target {
        // A failure mid-batch leaves the earlier members published.
        PublishTarget::FileRegistry { dir, dry_run } => {
            for (staged, manifest_path) in batch {
                let report = cabin_publish::publish_staged_to_file_registry(
                    staged,
                    &dir,
                    args.new_revision,
                    dry_run,
                )
                .with_context(|| format!("{label} {}", manifest_path.display()))?;
                emit_registry_publish_output(&report, args.format, reporter)?;
            }
        }
        // One shared `--output-dir` for the whole batch: distinct
        // names can flatten to one artifact stem (cabin-package's
        // filename rule), and the staging write fails CLOSED on a
        // byte mismatch - a stem-colliding same-version member
        // refuses, naming the file, rather than clobbering an
        // earlier member; such batches need separate invocations.
        PublishTarget::Staging(output_dir) => {
            for (staged, manifest_path) in batch {
                let report = cabin_publish::write_dry_run(&staged, &output_dir)
                    .with_context(|| format!("{label} {}", manifest_path.display()))?;
                emit_dry_run_output(&report, args.format, reporter)?;
            }
        }
        PublishTarget::Remote(index) => publish_batch_to_remote_registry(
            &index,
            batch.into_iter().map(|(staged, _)| staged).collect(),
            if args.skip_existing {
                cabin_registry_api::PublishMode::SkipExisting
            } else if args.new_revision {
                cabin_registry_api::PublishMode::NewRevision
            } else {
                cabin_registry_api::PublishMode::Plain
            },
            args.retry_rate_limits,
            args.format,
            reporter,
        )?,
    }
    if let Some(path) = &args.record {
        cabin_publish::VerificationRecord::new(ci, record).write(path)?;
    }
    Ok(())
}

/// What `--record` records of `staged`, and `--verified` requires of
/// it, when its dependencies are read from `dependencies`.
fn verified_package(
    staged: &cabin_package::StagedPackage,
    manifest_path: &Path,
    consumer_tests: Option<&Path>,
    dependencies: Option<&crate::cli::config::ResolvedIndexSource>,
) -> Result<cabin_publish::VerifiedPackage> {
    let tests = super::publish_verify::consumer_tests(staged, manifest_path, consumer_tests)?
        .map(|dir| {
            cabin_publish::tree_digest(&dir)
                .with_context(|| format!("failed to read {}", dir.display()))
        })
        .transpose()?;
    let index = dependencies.map(|source| match &source.kind {
        crate::cli::config::IndexSourceKind::Url(url) => url.clone(),
        crate::cli::config::IndexSourceKind::Path(path) => path.to_string(),
    });
    Ok(cabin_publish::VerifiedPackage::of(staged, tests, index)?)
}

/// The GitHub Actions run this process is a job of, as its runner
/// describes it.
fn ci_run() -> Result<Option<cabin_publish::CiRun>> {
    if std::env::var(cabin_env::GITHUB_ACTIONS).as_deref() != Ok("true") {
        return Ok(None);
    }
    let var = |name: &str| {
        std::env::var(name).with_context(|| format!("GitHub Actions did not set `{name}`"))
    };
    Ok(Some(cabin_publish::CiRun {
        repository: var(cabin_env::GITHUB_REPOSITORY)?,
        commit: var(cabin_env::GITHUB_SHA)?,
        run: var(cabin_env::GITHUB_RUN_ID)?,
        attempt: var(cabin_env::GITHUB_RUN_ATTEMPT)?,
    }))
}

/// Resolve the index source a registry-less `cabin publish` targets:
/// the `--index-url` flag (which skips config discovery entirely,
/// like `cabin login`), else the config-supplied registry source,
/// with `[source-replacement]` applied so the publish goes to the
/// origin a later fetch would actually contact.  Returns `None` when
/// the effective source is absent or a local path.
fn effective_publish_index_url(
    cli_index_url: Option<&str>,
    root_manifest: &Path,
) -> Result<Option<crate::cli::login::EffectiveRegistryIndex>> {
    let config = if cli_index_url.is_some() {
        cabin_config::EffectiveConfig::default()
    } else {
        crate::cli::config::load_effective_config_for_manifest(root_manifest)?
    };
    let Some(source) = crate::cli::config::resolve_index_source(None, cli_index_url, &config)?
    else {
        return Ok(None);
    };
    let locator = crate::cli::config::index_source_kind_to_locator(&source.kind);
    let resolution =
        crate::cli::patch::apply_source_replacement(locator, source.from_project, &config, false)?;
    let user_chosen = crate::cli::config::index_origin_user_chosen(&source, &resolution);
    match resolution.resolved {
        cabin_core::SourceLocator::IndexPath { .. } => Ok(None),
        cabin_core::SourceLocator::IndexUrl { url } => {
            Ok(Some(crate::cli::login::EffectiveRegistryIndex {
                url,
                user_chosen,
                from_cli: cli_index_url.is_some(),
            }))
        }
    }
}

/// The index a build under the configuration beside `root_manifest`
/// reads registry dependencies from, which a dry-run that names no registry
/// verifies against: `--index-url` (which skips config discovery, as
/// it does for a publish), else the configured source, else the
/// default registry, with `[source-replacement]` applied.
fn build_index_source(
    cli_index_url: Option<&str>,
    root_manifest: &Path,
) -> Result<crate::cli::config::ResolvedIndexSource> {
    let config = if cli_index_url.is_some() {
        cabin_config::EffectiveConfig::default()
    } else {
        crate::cli::config::load_effective_config_for_manifest(root_manifest)?
    };
    // Offline rules are the build's to apply, once it knows whether
    // the package has a registry dependency to read at all.
    let (locator, user_chosen) =
        match crate::cli::config::resolve_index_source(None, cli_index_url, &config)? {
            Some(source) => {
                let (resolution, user_chosen) =
                    crate::cli::config::resolve_index_locator(&source, &config, false)?;
                (resolution.resolved, user_chosen)
            }
            None => (
                crate::cli::config::default_index_locator(&config, false)?,
                false,
            ),
        };
    Ok(crate::cli::config::ResolvedIndexSource {
        kind: match locator {
            cabin_core::SourceLocator::IndexPath { path } => {
                crate::cli::config::IndexSourceKind::Path(path)
            }
            cabin_core::SourceLocator::IndexUrl { url } => {
                crate::cli::config::IndexSourceKind::Url(url)
            }
        },
        user_chosen,
        from_project: false,
    })
}

/// The one registry a registry-less batch publishes to.  `--index-url`
/// is an explicit whole-batch override (config discovery is skipped,
/// so every package resolves identically).  Without it, the effective
/// config of each package's workspace root - discovery plus
/// `[source-replacement]` - must name the same remote index URL: a
/// later member must never be published to a registry an earlier
/// member selected.  Agreement is byte equality of the resolved URLs -
/// nothing on this path canonicalizes spelling variants, and guessing
/// that two spellings mean one registry is how bytes land on the
/// wrong one - and the merged origin stays credential-eligible
/// (`user_chosen`) only when it would be for EVERY member alone.
/// Returns `None` - the local-staging error path - only when no
/// member resolves to a remote source; a batch mixing a remote member
/// with a local-or-absent one refuses, naming one member of each
/// kind.  Runs before staging, credential resolution, the OIDC
/// exchange, and every network read, so a refusal here has no remote
/// side effects.  Without `-Z remote-registry` both refusals answer
/// the standard experimental-feature error instead: config-supplied
/// HTTP indexes without the feature always fail with that diagnostic
/// (`docs/remote-registry.md`, "Publishing from the client"), and
/// which agreement refusal a batch would earn is feature-gated
/// detail.
fn effective_batch_index_url(
    cli_index_url: Option<&str>,
    remote_enabled: bool,
    selections: &[SinglePackage],
) -> Result<Option<crate::cli::login::EffectiveRegistryIndex>> {
    if cli_index_url.is_some() {
        return effective_publish_index_url(cli_index_url, &selections[0].root_manifest);
    }
    let mut remote: Option<(&Path, crate::cli::login::EffectiveRegistryIndex)> = None;
    let mut unresolved: Option<&Path> = None;
    for SinglePackage {
        manifest_path,
        root_manifest,
        ..
    } in selections
    {
        match effective_publish_index_url(None, root_manifest)? {
            Some(index) => match &mut remote {
                None => remote = Some((manifest_path, index)),
                Some((first_path, first)) => {
                    if first.url != index.url {
                        if !remote_enabled {
                            bail!(cabin_core::registry::remote_registry_command_error(
                                "cabin publish --index-url"
                            ));
                        }
                        bail!(
                            "the batch does not agree on one registry: {} publishes to `{}` but \
                             {} publishes to `{}`; publish them in separate invocations, or pass \
                             an explicit `--index-url` for the whole batch",
                            first_path.display(),
                            first.url,
                            manifest_path.display(),
                            index.url
                        );
                    }
                    first.user_chosen &= index.user_chosen;
                }
            },
            None => unresolved = unresolved.or(Some(manifest_path)),
        }
    }
    match (remote, unresolved) {
        (Some(_), Some(_)) if !remote_enabled => bail!(
            cabin_core::registry::remote_registry_command_error("cabin publish --index-url")
        ),
        (Some((remote_path, _)), Some(unresolved_path)) => bail!(
            "the batch does not agree on one registry: {} publishes to a remote registry but {} \
             resolves no remote index (a local or absent registry source); publish them in \
             separate invocations",
            remote_path.display(),
            unresolved_path.display()
        ),
        (Some((_, index)), None) => Ok(Some(index)),
        (None, _) => Ok(None),
    }
}

/// What the remote publish flow did, for the CLI report.
struct RemotePublishReport {
    name: cabin_core::PackageName,
    version: semver::Version,
    /// Normalized index origin the publish targeted.
    registry: String,
    checksum: cabin_core::Checksum,
    /// `true` on a `201` (version created); `false` on the
    /// idempotent `200` no-op for byte-identical re-publishes.
    created: bool,
    /// The response's optional `"verification"` field: `"pending"` on
    /// a registry with the asynchronous verification lifecycle, `None`
    /// on one without it.
    verification: Option<String>,
    /// The response's optional `"revision"` field: the packaging
    /// revision the archive published under.
    revision: Option<String>,
    warnings: Vec<String>,
}

fn no_api(origin: &str) -> String {
    format!(
        "registry `{origin}` does not declare an `api` URL in its config.json; publishing needs \
         one to locate the registry API origin"
    )
}

/// Exchange the run's OIDC token for a registry token at the `api`
/// origin the registry's public config.json declares.
fn exchange_token(index_url: &str, origin: &str) -> Result<crate::cli::trustpub::ExchangedToken> {
    let discovery =
        cabin_index_http::HttpIndex::open(index_url, cabin_index_http::HttpClient::new())?;
    let Some(api) = discovery.api()? else {
        bail!(no_api(origin));
    };
    crate::cli::trustpub::exchange(api)
}

/// The token a trusted-publishing run reads `registry` with while it
/// verifies; `None` for a run whose credential, if it has one, is the
/// stored one a build finds by itself.
fn verification_token(
    registry: &crate::cli::login::EffectiveRegistryIndex,
    reporter: Reporter,
) -> Result<Option<crate::cli::trustpub::ExchangedToken>> {
    let origin = cabin_credentials::normalize_origin(&registry.url)?;
    Ok(
        match crate::cli::trustpub::publish_credential(
            &registry.url,
            &origin,
            registry.user_chosen,
            registry.from_cli,
            reporter,
        )? {
            crate::cli::trustpub::PublishCredential::NeedsExchange => {
                Some(exchange_token(&registry.url, &origin)?)
            }
            _ => None,
        },
    )
}

/// Publish a staged batch to a remote registry (`-Z remote-registry`):
/// run the publish lints the local file-registry publish runs for
/// EVERY package first, then upload the framed bytes - the same
/// deterministic archive and canonical per-version metadata document -
/// to the API origin the registry's `config.json` declares, in the
/// order given.  Staging, verification, baselines, and publish lints
/// all complete before the first upload,
/// so a validation failure anywhere in the batch publishes nothing -
/// and, on the trusted-publishing leg, the minted token is spent only
/// on the registry round-trips (the baseline reads and
/// the uploads), never on the staging and build that precede the
/// exchange.  An UPLOAD failure necessarily leaves the earlier
/// members live (the registry has no cross-package transaction).
/// One credential serves the whole batch: a trusted-publishing run
/// exchanges one OIDC token here however many packages it publishes,
/// and another only when the registry refuses one the batch outlasted
/// ([`UploadClient`]; the build that precedes may have read the
/// registry on one of its own, [`verification_token`]).
///
/// The lint baselines ride the sparse-HTTP read path, authenticated
/// when the registry declares `auth-required`; the uploads themselves go
/// through `cabin-registry-api` with the same credential, paced on
/// the registry's `429` answers as
/// [`publish_with_rate_limit_pacing`] describes.
fn publish_batch_to_remote_registry(
    registry: &crate::cli::login::EffectiveRegistryIndex,
    all_staged: Vec<cabin_package::StagedPackage>,
    mode: cabin_registry_api::PublishMode,
    retry_rate_limits: bool,
    format: ResolveFormat,
    reporter: Reporter,
) -> Result<()> {
    let index_url = registry.url.as_str();

    // One credential resolution serves the reads and the API call
    // alike (`cli::trustpub` defines the precedence).  The
    // trusted-publishing exchange needs the discovered `api` origin,
    // so that leg opens the index tokenless first - fine on the
    // origins the exchange serves, whose config.json is public - and
    // reopens authenticated for the baseline reads below.  The
    // returned guard owns the minted token for exactly this function:
    // dropping it on any exit path best-effort revokes.
    let origin = cabin_credentials::normalize_origin(index_url)?;
    let (exchanged, token, minted_for, index) = match crate::cli::trustpub::publish_credential(
        index_url,
        &origin,
        registry.user_chosen,
        registry.from_cli,
        reporter,
    )? {
        crate::cli::trustpub::PublishCredential::NeedsExchange => {
            let exchanged = exchange_token(index_url, &origin)?;
            let token = exchanged.token().clone();
            let client = cabin_index_http::HttpClient::new().with_auth(
                cabin_index_http::RegistryAuth::for_index_url(index_url, token.clone())?,
            );
            (
                Some(exchanged),
                Some(token),
                None,
                cabin_index_http::HttpIndex::open(index_url, client)?,
            )
        }
        credential => {
            let (token, minted_for) = match credential {
                crate::cli::trustpub::PublishCredential::Token { token, api_url } => {
                    (Some(token), api_url)
                }
                crate::cli::trustpub::PublishCredential::None { expired_at } => {
                    // No stored credential (or an expired session):
                    // an interactive terminal is offered the login
                    // flow inline - for a user-chosen registry only -
                    // and the publish proceeds with the fresh
                    // session; otherwise an expired session fails
                    // here with its cause, and a truly absent
                    // credential proceeds tokenless into the
                    // server's own `authentication required` answer.
                    crate::cli::login::offer_interactive_login(
                        index_url,
                        &origin,
                        expired_at.as_deref(),
                        registry.user_chosen,
                        reporter,
                    )?
                    .map(|session| (session.token, session.api_url))
                    .unzip()
                }
                crate::cli::trustpub::PublishCredential::NeedsExchange => {
                    unreachable!("handled by the arm above")
                }
            };
            let mut client = cabin_index_http::HttpClient::new();
            if let Some(token) = token.clone() {
                client = client.with_auth(cabin_index_http::RegistryAuth::for_index_url(
                    index_url, token,
                )?);
            }
            (
                None,
                token,
                minted_for,
                cabin_index_http::HttpIndex::open(index_url, client)?,
            )
        }
    };
    // The mutation client targets the origin the credential belongs
    // to.  On the exchange leg that is the origin the token was
    // MINTED for - the first config.json read's `api` - never the
    // reopened index's answer: a config.json that changes between the
    // two reads must not route the minted token to a different
    // origin.
    let api = match &exchanged {
        Some(exchanged) => exchanged.api_url(),
        None => match index.api_for(minted_for.as_deref())? {
            Some(api) => api,
            None => bail!(no_api(&origin)),
        },
    };
    reporter.aux_verbose(format_args!(
        "cabin: registry api = {}",
        cabin_core::escape_control_chars(api)
    ));

    // Baselines and publish lints for the WHOLE batch before the
    // first upload: a lint rejection (or a broken baseline read)
    // anywhere must publish nothing, and only network reads run here.
    let mut checked: Vec<(cabin_package::StagedPackage, String, Vec<String>)> = Vec::new();
    for staged in all_staged {
        // The PL3 baseline is the registry's own view of the already-
        // published versions; a package the registry does not know
        // yet simply has an empty baseline (first publish).
        let mut published: Vec<_> = match index.fetch_package(&staged.name) {
            Ok(entry) => entry
                .versions
                .into_iter()
                .map(|(version, meta)| (version, meta.standards))
                .collect(),
            Err(cabin_index_http::IndexHttpError::PackageNotFound { .. }) => Vec::new(),
            Err(err) => {
                return Err(anyhow::Error::from(err).context(format!(
                    "reading the published baseline for {}",
                    staged.name.as_str()
                )));
            }
        };
        // The ordered batch simulates sequential publishes: a later
        // version's baseline must also include the same-name versions
        // this invocation publishes before it, which the registry
        // cannot know yet.
        published.extend(
            checked
                .iter()
                .filter(|(earlier, _, _)| earlier.name == staged.name)
                .map(|(earlier, _, _)| {
                    (earlier.version.clone(), earlier.metadata.standards.clone())
                }),
        );
        // A lint rejection renders target names, not package names; in
        // a batch only this context says WHICH member to fix.
        let warnings = cabin_publish::staged_lint_warnings(&staged, &published)
            .with_context(|| format!("linting {} {}", staged.name.as_str(), staged.version))?;
        let metadata_json = cabin_package::metadata::render_canonical_json(&staged.metadata)?;
        checked.push((staged, metadata_json, warnings));
    }

    // Upload in the order given, reporting each package the moment
    // its receipt arrives: an upload failure later in the batch must
    // not swallow the checksums, revisions, and verification notices
    // of the packages already live on the registry.
    let pace = checked.len() > 1 || retry_rate_limits;
    let mut uploads = UploadClient {
        client: cabin_registry_api::RegistryApi::new(api, token)?,
        exchanged,
    };
    for (staged, metadata_json, warnings) in checked {
        let receipt = match publish_with_rate_limit_pacing(
            &mut uploads,
            &staged,
            metadata_json.as_bytes(),
            mode,
            pace,
            reporter,
        ) {
            Err(error)
                if matches!(
                    error.downcast_ref(),
                    Some(cabin_registry_api::RegistryApiError::VersionExists { .. })
                ) =>
            {
                emit_skipped_output(&staged, &origin, format)?;
                continue;
            }
            receipt => receipt.with_context(|| {
                format!("publishing {} {}", staged.name.as_str(), staged.version)
            })?,
        };
        let report = RemotePublishReport {
            name: staged.name,
            version: staged.version,
            registry: origin.clone(),
            checksum: staged.checksum,
            created: matches!(receipt.outcome, cabin_registry_api::PublishOutcome::Created),
            verification: receipt.verification,
            revision: receipt.revision,
            warnings,
        };
        emit_remote_publish_output(&report, format, reporter)?;
    }
    Ok(())
}

/// The client uploads go through.  On the trusted-publishing leg it
/// owns the exchanged token, which it can exchange again once the
/// registry refuses it: a batch may outlast one token's lifetime.
struct UploadClient {
    client: cabin_registry_api::RegistryApi,
    exchanged: Option<crate::cli::trustpub::ExchangedToken>,
}

impl UploadClient {
    /// Replaces an exchanged token with a fresh one for the same API
    /// origin, revoking the old one; false off the trusted-publishing
    /// leg, which has nothing to renew.
    fn renew(&mut self) -> Result<bool> {
        let Some(exchanged) = &self.exchanged else {
            return Ok(false);
        };
        let renewed = crate::cli::trustpub::exchange(exchanged.api_url())?;
        self.client =
            cabin_registry_api::RegistryApi::new(renewed.api_url(), Some(renewed.token().clone()))?;
        self.exchanged = Some(renewed);
        Ok(true)
    }
}

/// Attempts per package.  The default publish bucket refills one
/// token per minute, so a drained bucket needs at most one advertised
/// wait per token; a handful of attempts rides that out without
/// masking a persistently failing package.
const MAX_PUBLISH_ATTEMPTS: u32 = 5;

/// Fallback delay when the `429` carries no usable `Retry-After`,
/// matching the default class's one-token refill time.
const DEFAULT_RETRY_DELAY_SECS: u64 = 60;

/// Ceiling on any advertised delay, so a corrupt or hostile value can
/// never stall a batch for hours.
const MAX_RETRY_DELAY_SECS: u64 = 300;

/// Upload one staged package.  In a multi-package batch the
/// registry's `429` answers are waited out: a serial batch can outrun
/// the per-user publish bucket, and every attempt - byte-identical
/// no-ops included - charges it, so a rate-limited upload is retried
/// after the server-advertised delay instead of failing the batch.
/// The typed [`cabin_registry_api::RegistryApiError::RateLimited`] is
/// the signal - in-process, unspoofable by server-controlled detail
/// text.  `pace` is false for a bare single-package publish, which
/// fails fast on `429` - an unconditional wait would
/// turn a plain rate-limit refusal into twenty silent minutes of CI
/// time - and true for multi-package batches and
/// `--retry-rate-limits` (automation whose reruns hit the same
/// drained bucket).  Every other error fails fast.
fn publish_with_rate_limit_pacing(
    uploads: &mut UploadClient,
    staged: &cabin_package::StagedPackage,
    metadata_json: &[u8],
    mode: cabin_registry_api::PublishMode,
    pace: bool,
    reporter: Reporter,
) -> Result<cabin_registry_api::PublishReceipt> {
    // One id for every attempt: the registry counts a retried upload
    // once.
    let upload_id = cabin_registry_api::UploadId::random();
    let mut attempt = 0;
    let mut renewed = false;
    loop {
        attempt += 1;
        match uploads.client.publish(
            staged.name.as_str(),
            &staged.version,
            metadata_json,
            &staged.archive_bytes,
            mode,
            &upload_id,
        ) {
            Err(cabin_registry_api::RegistryApiError::RateLimited { retry_after_secs })
                if pace && attempt < MAX_PUBLISH_ATTEMPTS =>
            {
                // One extra second over the advertised wait: the
                // server rounds its own estimate up, but the bucket
                // timestamps and this clock are not the same clock.
                let delay_secs = retry_after_secs
                    .unwrap_or(DEFAULT_RETRY_DELAY_SECS)
                    .min(MAX_RETRY_DELAY_SECS)
                    + 1;
                reporter.warning(format_args!(
                    "the registry rate limited {} {}; retrying in {delay_secs}s (attempt \
                     {attempt} of {MAX_PUBLISH_ATTEMPTS})",
                    staged.name.as_str(),
                    staged.version,
                ));
                std::thread::sleep(std::time::Duration::from_secs(delay_secs));
            }
            // An exchanged token the registry refuses has expired under
            // a long batch; a token refused again right after its
            // renewal is a real refusal.
            Err(cabin_registry_api::RegistryApiError::TokenRejected { .. })
                if !renewed && uploads.renew()? =>
            {
                renewed = true;
            }
            other => return Ok(other?),
        }
    }
}

/// A `--skip-existing` member the registry already holds.
fn emit_skipped_output(
    staged: &cabin_package::StagedPackage,
    registry: &str,
    format: ResolveFormat,
) -> Result<()> {
    match format {
        ResolveFormat::Human => {
            outln!(
                "Skipped {} {}: {registry} already holds it",
                staged.name.as_str(),
                staged.version
            )?;
            Ok(())
        }
        ResolveFormat::Json => crate::print_json_line(
            &serde_json::json!({
                "published": false,
                "skipped": true,
                "name": staged.name.as_str(),
                "version": staged.version.to_string(),
                "registry": registry,
            }),
            "failed to serialize publish output as JSON",
        ),
    }
}

fn emit_remote_publish_output(
    report: &RemotePublishReport,
    format: ResolveFormat,
    reporter: Reporter,
) -> Result<()> {
    match format {
        ResolveFormat::Human => {
            print_remote_publish_human(report)?;
            print_lint_warnings(reporter, &report.warnings);
            Ok(())
        }
        ResolveFormat::Json => print_remote_publish_json(report),
    }
}

fn print_remote_publish_human(report: &RemotePublishReport) -> Result<()> {
    if report.created {
        outln!(
            "Published {} {} to {}",
            report.name.as_str(),
            report.version,
            report.registry
        )?;
    } else {
        // Mirror the local flows' "re-running with identical input
        // succeeds" semantics: the bytes are already there, so the
        // run reports the no-op and exits successfully.
        outln!(
            "{} {} is already published to {} with identical bytes; nothing to do",
            report.name.as_str(),
            report.version,
            report.registry
        )?;
    }
    outln!("  checksum: {}", report.checksum)?;
    if let Some(revision) = &report.revision {
        outln!("  revision: {revision}")?;
    }
    // A registry with the asynchronous verification lifecycle accepts
    // the upload as pending; say when it becomes resolvable.
    if report.verification.as_deref() == Some("pending") {
        outln!(
            "  verification: pending (the version was accepted and becomes resolvable \
             after verification, typically within a few minutes)"
        )?;
    }
    Ok(())
}

fn print_remote_publish_json(report: &RemotePublishReport) -> Result<()> {
    let value = serde_json::json!({
        "published": true,
        "no_op": !report.created,
        "name": report.name.as_str(),
        "version": report.version.to_string(),
        "registry": report.registry,
        "checksum": report.checksum,
        "revision": report.revision,
        "verification": report.verification,
        "warnings": report.warnings,
    });
    crate::print_json_line(&value, "failed to serialize publish output as JSON")
}

pub(super) fn emit_package_output(
    artifact: &cabin_package::PackagedArtifact,
    format: ResolveFormat,
) -> Result<()> {
    match format {
        ResolveFormat::Human => print_package_human(artifact),
        ResolveFormat::Json => print_package_json(artifact),
    }
}

pub(super) fn print_package_human(artifact: &cabin_package::PackagedArtifact) -> Result<()> {
    outln!("Packaged {} {}", artifact.name.as_str(), artifact.version)?;
    outln!(
        "  archive: {}",
        cabin_core::escape_control_chars(&artifact.archive_path.display().to_string())
    )?;
    outln!(
        "  metadata: {}",
        cabin_core::escape_control_chars(&artifact.metadata_path.display().to_string())
    )?;
    outln!("  checksum: {}", artifact.checksum)?;
    Ok(())
}

pub(super) fn print_package_json(artifact: &cabin_package::PackagedArtifact) -> Result<()> {
    let value = serde_json::json!({
        "name": artifact.name.as_str(),
        "version": artifact.version.to_string(),
        "archive_path": artifact.archive_path,
        "metadata_path": artifact.metadata_path,
        "checksum": artifact.checksum,
    });
    crate::print_pretty_json(&value, "failed to serialize package output as JSON")
}

pub(super) fn emit_dry_run_output(
    report: &cabin_publish::DryRunReport,
    format: ResolveFormat,
    reporter: Reporter,
) -> Result<()> {
    match format {
        ResolveFormat::Human => {
            print_dry_run_human(report)?;
            print_lint_warnings(reporter, &report.warnings);
            Ok(())
        }
        ResolveFormat::Json => print_dry_run_json(report),
    }
}

pub(super) fn print_dry_run_human(report: &cabin_publish::DryRunReport) -> Result<()> {
    outln!(
        "Publish dry-run for {} {}",
        report.name.as_str(),
        report.version
    )?;
    outln!("")?;
    outln!("Generated:")?;
    outln!(
        "  archive: {}",
        cabin_core::escape_control_chars(&report.archive_path.display().to_string())
    )?;
    outln!(
        "  metadata: {}",
        cabin_core::escape_control_chars(&report.metadata_path.display().to_string())
    )?;
    outln!("  checksum: {}", report.checksum)?;
    outln!("")?;
    outln!("This was a dry run. No registry was modified.")?;
    if report.standards_check_skipped {
        outln!("Patch-release requirement check (PL3) skipped: no registry to compare against.")?;
    }
    Ok(())
}

pub(super) fn print_dry_run_json(report: &cabin_publish::DryRunReport) -> Result<()> {
    let value = serde_json::json!({
        "dry_run": true,
        "name": report.name.as_str(),
        "version": report.version.to_string(),
        "archive_path": report.archive_path,
        "metadata_path": report.metadata_path,
        "checksum": report.checksum,
        "registry_modified": report.registry_modified,
        "warnings": report.warnings,
        "standards_check_skipped": report.standards_check_skipped,
    });
    crate::print_json_line(&value, "failed to serialize publish dry-run output as JSON")
}

pub(super) fn emit_registry_publish_output(
    report: &cabin_publish::RegistryPublishReport,
    format: ResolveFormat,
    reporter: Reporter,
) -> Result<()> {
    match format {
        ResolveFormat::Human => {
            print_registry_publish_human(report)?;
            print_lint_warnings(reporter, &report.warnings);
            Ok(())
        }
        ResolveFormat::Json => print_registry_publish_json(report),
    }
}

/// Print non-rejecting standard-compatibility lint warnings (PL2, PL3)
/// through the reporter's stderr warning channel, one per line, so
/// human-mode stdout stays the report and CI logs still capture the
/// advice.
fn print_lint_warnings(reporter: Reporter, warnings: &[String]) {
    for message in warnings {
        reporter.warning(format_args!("{message}"));
    }
}

pub(super) fn print_registry_publish_human(
    report: &cabin_publish::RegistryPublishReport,
) -> Result<()> {
    if report.dry_run {
        outln!(
            "Publish dry-run for {} {} against file registry",
            report.name.as_str(),
            report.version
        )?;
    } else if report.no_op {
        // Mirror the remote flow's idempotent wording: the bytes are
        // already recorded under this revision, so the run succeeds
        // without rewriting anything.
        outln!(
            "{} {} is already published to the file registry with identical bytes; nothing to do",
            report.name.as_str(),
            report.version
        )?;
    } else {
        outln!(
            "Published {} {} to file registry",
            report.name.as_str(),
            report.version
        )?;
    }
    outln!(
        "  registry: {}",
        cabin_core::escape_control_chars(&report.registry_dir.display().to_string())
    )?;
    outln!(
        "  package index: {}",
        cabin_core::escape_control_chars(&report.package_index_path.display().to_string())
    )?;
    outln!(
        "  artifact: {}",
        cabin_core::escape_control_chars(&report.artifact_path.display().to_string())
    )?;
    outln!("  checksum: {}", report.checksum)?;
    outln!("  revision: {}", report.revision)?;
    if report.dry_run {
        outln!("")?;
        if report.registry_initialized {
            outln!("Registry would be initialized at this path.")?;
        }
        outln!("This was a dry run. No registry was modified.")?;
    } else if report.registry_initialized {
        outln!("")?;
        outln!("Registry was initialized at this path.")?;
    }
    Ok(())
}

pub(super) fn print_registry_publish_json(
    report: &cabin_publish::RegistryPublishReport,
) -> Result<()> {
    let value = serde_json::json!({
        "published": !report.dry_run,
        "dry_run": report.dry_run,
        "name": report.name.as_str(),
        "version": report.version.to_string(),
        "registry_dir": report.registry_dir,
        "package_index_path": report.package_index_path,
        "artifact_path": report.artifact_path,
        "checksum": report.checksum,
        "revision": report.revision,
        "no_op": report.no_op,
        "source_path": report.source_path,
        "registry_modified": report.registry_modified,
        "registry_initialized": report.registry_initialized,
        "warnings": report.warnings,
    });
    crate::print_json_line(&value, "failed to serialize publish output as JSON")
}
