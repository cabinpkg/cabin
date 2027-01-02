//! The zone's WAF rules in `infra/core/rules/` (the expressions Terraform
//! sends), run by Cloudflare's own Rules-language engine.
//! `block-suspicious-paths`: package names and versions can look like an
//! exploit path (`wp-` names, `1.0.0-rc.php` versions), so the rule must let
//! every registry path that carries one through and keep blocking the
//! scanner paths. `public-hosts`: the index and archives hosts answer only
//! reads of what their buckets serve. `private-alpha`: until anonymous reads
//! open, they serve only `config.json`. `blocked-revisions`: the archives it
//! names are refused on every host. `challenge-website-traffic`: the website
//! asks for a browser check, except where a machine or a reader without
//! scripts must get through. The functions are defined as Cloudflare's Rules
//! language documents them; Cloudflare normalizes the path before the rules
//! run, which this does not model.

// The functions' signature is wirefilter's function pointer type.
#![expect(clippy::unnecessary_wraps)]

use wirefilter::{
    ExecutionContext, FunctionArgs, LhsValue, Scheme, SchemeBuilder, SimpleFunctionArgKind,
    SimpleFunctionDefinition, SimpleFunctionImpl, SimpleFunctionParam, Type,
};

const SUSPICIOUS_PATHS: &str = include_str!("../../../infra/core/rules/block-suspicious-paths.txt");
const PUBLIC_HOSTS: &str = include_str!("../../../infra/core/rules/public-hosts.txt");
const PRIVATE_ALPHA: &str = include_str!("../../../infra/core/rules/private-alpha.txt");
const BLOCKED_REVISIONS: &str = include_str!("../../../infra/core/rules/blocked-revisions.txt");
const CHALLENGE: &str = include_str!("../../../infra/core/rules/challenge-website-traffic.txt");

const FIELDS: [&str; 4] = [
    "http.host",
    "http.request.method",
    "http.request.uri.path",
    "http.request.uri.query",
];

fn param(arg_kind: SimpleFunctionArgKind) -> SimpleFunctionParam {
    SimpleFunctionParam {
        arg_kind,
        val_type: Type::Bytes,
    }
}

fn function(
    params: Box<[SimpleFunctionParam]>,
    return_type: Type,
    implementation: for<'i, 'a> fn(FunctionArgs<'i, 'a>) -> Option<LhsValue<'a>>,
) -> SimpleFunctionDefinition {
    SimpleFunctionDefinition {
        params,
        opt_params: Box::new([]),
        return_type,
        implementation: SimpleFunctionImpl::new(implementation),
    }
}

fn bytes(arg: Option<Result<LhsValue<'_>, Type>>) -> Vec<u8> {
    match arg {
        Some(Ok(LhsValue::Bytes(bytes))) => bytes.to_vec(),
        other => panic!("expected bytes, got {other:?}"),
    }
}

/// `lower`: only the uppercase ASCII bytes change.
fn lower<'a>(args: FunctionArgs<'_, 'a>) -> Option<LhsValue<'a>> {
    Some(LhsValue::Bytes(
        bytes(args.next()).to_ascii_lowercase().into(),
    ))
}

fn starts_with<'a>(args: FunctionArgs<'_, 'a>) -> Option<LhsValue<'a>> {
    let (source, prefix) = (bytes(args.next()), bytes(args.next()));
    Some(LhsValue::Bool(source.starts_with(&prefix)))
}

fn ends_with<'a>(args: FunctionArgs<'_, 'a>) -> Option<LhsValue<'a>> {
    let (source, suffix) = (bytes(args.next()), bytes(args.next()));
    Some(LhsValue::Bool(source.ends_with(&suffix)))
}

fn scheme() -> Scheme {
    let mut builder = SchemeBuilder::new();
    for field in FIELDS {
        builder.add_field(field, Type::Bytes).unwrap();
    }
    builder.add_field("cf.client.bot", Type::Bool).unwrap();
    builder
        .add_function(
            "lower",
            function(
                Box::new([param(SimpleFunctionArgKind::Field)]),
                Type::Bytes,
                lower,
            ),
        )
        .unwrap();
    for (name, implementation) in [
        ("starts_with", starts_with as _),
        ("ends_with", ends_with as _),
    ] {
        builder
            .add_function(
                name,
                function(
                    Box::new([
                        param(SimpleFunctionArgKind::Field),
                        param(SimpleFunctionArgKind::Literal),
                    ]),
                    Type::Bool,
                    implementation,
                ),
            )
            .unwrap();
    }
    builder.build()
}

/// Whether `rule` applies to each request, given as `FIELDS` in order.
fn blocked(rule: &str, requests: &[[&str; 4]]) -> Vec<bool> {
    evaluate(rule, requests, false)
}

/// `verified_bot`: whether the requests come from a crawler that Cloudflare
/// has verified.
fn evaluate(rule: &str, requests: &[[&str; 4]], verified_bot: bool) -> Vec<bool> {
    let scheme = scheme();
    let filter = scheme.parse(rule).unwrap().compile();
    requests
        .iter()
        .map(|request| {
            let mut ctx = ExecutionContext::new(&scheme);
            ctx.set_field_value(scheme.get_field("cf.client.bot").unwrap(), verified_bot)
                .unwrap();
            for (field, value) in FIELDS.iter().zip(request) {
                ctx.set_field_value(scheme.get_field(field).unwrap(), *value)
                    .unwrap();
            }
            filter.execute(&ctx).unwrap()
        })
        .collect()
}

fn blocked_paths(paths: &[&str]) -> Vec<bool> {
    let requests: Vec<_> = paths
        .iter()
        .map(|path| ["cabinpkg.com", "GET", path, ""])
        .collect();
    blocked(SUSPICIOUS_PATHS, &requests)
}

#[test]
fn registry_paths_with_exploit_like_names_and_versions_pass() {
    let paths = [
        "/",
        "/config.json",
        "/catalog.json",
        "/healthz",
        "/packages/wp-org/wp-cli.json",
        "/archives/wp-org/wp-cli/wp-org-wp-cli-1.0.0-rc.php-0a1b2c3d4e5f6a7b.zip",
        "/archives/acme/zlib/acme-zlib-2.0.0-x.tfstate-0a1b2c3d4e5f6a7b.zip",
        "/packages/acme/wp-cli/1.0.0-rc.php/",
        "/packages/acme/zlib/2.0.0-x.tfstate/source/",
        "/api/v1/packages/acme/wp-cli/1.0.0-rc.php",
        "/api/v1/packages/acme/zlib/1.0.0-a.php/yank",
        "/api/v1/packages/acme/zlib/2.0.0-x.tfstate",
        "/api/v1/user/package/wp-org/wp-cli",
        "/api/v1/user/source/acme/zlib/1.0.0-rc.php",
        "/api/v1/stats/packages/wp-org/wp-cli",
        "/api/auth/claim/wp-org",
    ];
    assert_eq!(blocked_paths(&paths), vec![false; paths.len()], "{paths:?}");
}

#[test]
fn scanner_paths_stay_blocked() {
    let paths = [
        "/.env",
        "/api/.env",
        "/packages/.git/config",
        "/archives/.aws/credentials",
        "/.git",
        "/.next/server/app.js",
        "/.output/server/index.mjs",
        "/proc/self/environ",
        "/certs/server.key",
        "/firebase-credentials.json",
        "/sa.json",
        "/wp-login.php",
        "/WP-ADMIN/",
        "/index.php",
        "/index.php/x",
        "/terraform.tfstate",
        "/API/wp-login.php",
    ];
    assert_eq!(blocked_paths(&paths), vec![true; paths.len()], "{paths:?}");
}

const INDEX: &str = "index.cabinpkg.com";
const STATIC: &str = "static.cabinpkg.com";
const ARCHIVE: &str = "/archives/acme/zlib/acme-zlib-1.0.0-0a1b2c3d4e5f6a7b.zip";

#[test]
fn public_hosts_serve_reads_of_their_objects() {
    let requests = [
        [INDEX, "GET", "/config.json", ""],
        [INDEX, "HEAD", "/catalog.json", ""],
        [INDEX, "GET", "/packages/acme/zlib.json", ""],
        [INDEX, "OPTIONS", "/packages/wp-org/wp-cli.json", ""],
        [STATIC, "GET", ARCHIVE, ""],
        [STATIC, "HEAD", ARCHIVE, ""],
        [STATIC, "OPTIONS", ARCHIVE, ""],
        // The rule leaves the other hosts alone.
        [
            "cabinpkg.com",
            "POST",
            "/api/v1/packages/acme/zlib/1.0.0",
            "x=1",
        ],
        [
            "registry.cabinpkg.com",
            "GET",
            "/packages/acme/zlib.json",
            "x=1",
        ],
    ];
    assert_eq!(
        blocked(PUBLIC_HOSTS, &requests),
        vec![false; requests.len()],
        "{requests:?}"
    );
}

#[test]
fn public_hosts_refuse_other_methods_paths_and_queries() {
    let requests = [
        [INDEX, "POST", "/config.json", ""],
        [INDEX, "GET", "/config.json", "x=1"],
        [INDEX, "GET", "/", ""],
        [INDEX, "GET", "/packages/acme/zlib.zip", ""],
        [INDEX, "GET", ARCHIVE, ""],
        [STATIC, "PUT", ARCHIVE, ""],
        [STATIC, "DELETE", ARCHIVE, ""],
        [STATIC, "GET", ARCHIVE, "download"],
        [STATIC, "GET", "/", ""],
        [STATIC, "GET", "/config.json", ""],
        [STATIC, "GET", "/packages/acme/zlib.json", ""],
        [STATIC, "GET", "/archives/acme/zlib/notes.txt", ""],
    ];
    assert_eq!(
        blocked(PUBLIC_HOSTS, &requests),
        vec![true; requests.len()],
        "{requests:?}"
    );
}

#[test]
fn private_alpha_leaves_only_config_json_public() {
    let requests = [
        [INDEX, "GET", "/config.json", ""],
        [INDEX, "GET", "/catalog.json", ""],
        [INDEX, "GET", "/packages/acme/zlib.json", ""],
        [STATIC, "GET", ARCHIVE, ""],
        [STATIC, "OPTIONS", ARCHIVE, ""],
        [STATIC, "GET", "/config.json", ""],
        [
            "registry.cabinpkg.com",
            "GET",
            "/packages/acme/zlib.json",
            "",
        ],
        ["cabinpkg.com", "GET", "/api/v1/user", ""],
    ];
    assert_eq!(
        blocked(PRIVATE_ALPHA, &requests),
        [false, true, true, true, true, true, false, false],
        "{requests:?}"
    );
}

#[test]
fn a_blocked_revision_is_refused_on_every_host_and_no_other_is() {
    let probe = "/archives/acme/zlib/acme-zlib-1.0.0-0000000000000000.zip";
    let refused = [
        [STATIC, "GET", probe, ""],
        [STATIC, "HEAD", probe, ""],
        ["registry.cabinpkg.com", "GET", probe, ""],
        ["registry.cabinpkg.com", "HEAD", probe, ""],
        ["registry.cabinpkg.com", "GET", probe, "x=1"],
    ];
    assert_eq!(
        blocked(BLOCKED_REVISIONS, &refused),
        vec![true; refused.len()],
        "{refused:?}"
    );
    let prerelease =
        "/archives/acme/zlib/acme-zlib-1.0.0-rc-0000000000000000.zip-0a1b2c3d4e5f6a7b.zip";
    let served = [
        [STATIC, "GET", ARCHIVE, ""],
        ["registry.cabinpkg.com", "GET", ARCHIVE, ""],
        ["registry.cabinpkg.com", "GET", prerelease, ""],
        [STATIC, "HEAD", prerelease, ""],
        [
            "cabinpkg.com",
            "PUT",
            "/api/v1/packages/acme/zlib/1.0.0-rc-0000000000000000.zip",
            "",
        ],
        [
            "cabinpkg.com",
            "PATCH",
            "/api/v1/admin/versions/acme/zlib/1.0.0-rc-0000000000000000.zip",
            "",
        ],
        [INDEX, "GET", "/config.json", ""],
        [INDEX, "GET", "/packages/acme/zlib.json", ""],
        [
            "cabinpkg.com",
            "GET",
            "/api/v1/user/source/acme/zlib/1.0.0",
            "",
        ],
    ];
    assert_eq!(
        blocked(BLOCKED_REVISIONS, &served),
        vec![false; served.len()],
        "{served:?}"
    );
}

/// The runbook's incident form (`api/README.md`, "Block a revision"): the
/// source viewer's route names no revision, so the package is named there.
#[test]
fn the_incident_form_also_stops_the_source_viewer() {
    let rule = r#"
starts_with(http.request.uri.path, "/archives/") and
ends_with(http.request.uri.path, "-0000000000000000.zip")
or (starts_with(http.request.uri.path, "/archives/") and
    ends_with(http.request.uri.path, "-0a1b2c3d4e5f6a7b.zip"))
or starts_with(http.request.uri.path, "/api/v1/user/source/acme/zlib/")
"#;
    let source = "/api/v1/user/source/acme/zlib/1.0.0";
    let requests = [
        [STATIC, "GET", ARCHIVE, ""],
        ["registry.cabinpkg.com", "GET", ARCHIVE, ""],
        ["cabinpkg.com", "GET", source, ""],
        [
            STATIC,
            "GET",
            "/archives/acme/zlib/acme-zlib-1.0.0-0a1b2c3d4e5f6a7b.zip-0123456789abcdef.zip",
            "",
        ],
        [
            "cabinpkg.com",
            "GET",
            "/api/v1/user/source/acme/zlib-ng/1.0.0-0a1b2c3d4e5f6a7b.zip",
            "",
        ],
        [
            "cabinpkg.com",
            "GET",
            "/api/v1/packages/acme/zlib/1.0.0",
            "",
        ],
    ];
    assert_eq!(
        blocked(rule, &requests),
        [true, true, true, false, false, false],
        "{requests:?}"
    );
}

#[test]
fn machines_and_policy_readers_meet_no_challenge() {
    let requests = [
        ["cabinpkg.com", "GET", "/policies", ""],
        ["cabinpkg.com", "GET", "/policies/", ""],
        ["cabinpkg.com", "HEAD", "/policies/", ""],
        ["cabinpkg.com", "GET", "/policies/privacy", ""],
        ["cabinpkg.com", "GET", "/policies/privacy/", ""],
        ["cabinpkg.com", "HEAD", "/policies/privacy", ""],
        ["cabinpkg.com", "HEAD", "/policies/privacy/", ""],
        ["cabinpkg.com", "GET", "/policies/rights", ""],
        ["cabinpkg.com", "GET", "/policies/rights/", ""],
        ["cabinpkg.com", "HEAD", "/policies/rights", ""],
        ["cabinpkg.com", "HEAD", "/policies/rights/", ""],
        ["cabinpkg.com", "GET", "/.well-known/security.txt", ""],
        ["cabinpkg.com", "GET", "/_astro/index.css", ""],
        ["cabinpkg.com", "HEAD", "/_astro/index.css", ""],
        ["cabinpkg.com", "GET", "/mark-steel.svg", ""],
        ["cabinpkg.com", "HEAD", "/mark-steel.svg", ""],
        ["cabinpkg.com", "PUT", "/api/v1/packages/new", ""],
        ["cabinpkg.com", "GET", "/demo.gif", ""],
        ["cabinpkg.com", "GET", "/bimi.svg", ""],
        ["cabinpkg.com", "GET", "/catalog-provenance.json", ""],
        ["cabinpkg.com", "GET", "/third-party-notices.txt", ""],
        ["registry.cabinpkg.com", "GET", "/healthz", ""],
        [INDEX, "GET", "/config.json", ""],
    ];
    assert_eq!(
        blocked(CHALLENGE, &requests),
        vec![false; requests.len()],
        "{requests:?}"
    );
    let home = [["cabinpkg.com", "GET", "/", ""]];
    assert_eq!(evaluate(CHALLENGE, &home, true), [false]);
}

#[test]
fn the_rest_of_the_website_stays_challenged() {
    let requests = [
        ["cabinpkg.com", "GET", "/", ""],
        ["cabinpkg.com", "GET", "/packages/acme/zlib/", ""],
        ["cabinpkg.com", "GET", "/account/", ""],
        ["cabinpkg.com", "POST", "/_astro/index.css", ""],
        ["cabinpkg.com", "OPTIONS", "/_astro/index.css", ""],
        ["cabinpkg.com", "PUT", "/_astro/index.css", ""],
        ["cabinpkg.com", "DELETE", "/_astro/index.css", ""],
        ["cabinpkg.com", "GET", "/_astro", ""],
        ["cabinpkg.com", "GET", "/_astro-old/index.css", ""],
        ["cabinpkg.com", "GET", "/_ASTRO/index.css", ""],
        ["cabinpkg.com", "GET", "/docs/_astro/index.css", ""],
        ["cabinpkg.com", "POST", "/mark-steel.svg", ""],
        ["cabinpkg.com", "OPTIONS", "/mark-steel.svg", ""],
        ["cabinpkg.com", "GET", "/mark-steel.svg/", ""],
        ["cabinpkg.com", "GET", "/mark-steel.svg.bak", ""],
        ["cabinpkg.com", "GET", "/mark-white.svg", ""],
        ["cabinpkg.com", "GET", "/favicon.ico", ""],
        ["cabinpkg.com", "GET", "/site.webmanifest", ""],
        ["cabinpkg.com", "GET", "/docs/mark-steel.svg", ""],
        ["cabinpkg.com", "POST", "/policies/", ""],
        ["cabinpkg.com", "OPTIONS", "/policies/", ""],
        ["cabinpkg.com", "GET", "/policies-old", ""],
        ["cabinpkg.com", "GET", "/policies/other/", ""],
        ["cabinpkg.com", "POST", "/policies/privacy/", ""],
        ["cabinpkg.com", "GET", "/policies/privacy-old", ""],
        ["cabinpkg.com", "GET", "/policies/privacy/other", ""],
        ["cabinpkg.com", "POST", "/policies/rights/", ""],
        ["cabinpkg.com", "GET", "/policies/rights-old", ""],
        ["cabinpkg.com", "GET", "/policies/rights/other", ""],
        ["cabinpkg.com", "GET", "/docs/policies/", ""],
        ["cabinpkg.com", "GET", "/security.txt", ""],
        ["cabinpkg.com", "GET", "/.well-known/security.txt.bak", ""],
        ["cabinpkg.com", "GET", "/.well-known/other.txt", ""],
        ["cabinpkg.com", "POST", "/.well-known/security.txt", ""],
    ];
    assert_eq!(
        blocked(CHALLENGE, &requests),
        vec![true; requests.len()],
        "{requests:?}"
    );
}
