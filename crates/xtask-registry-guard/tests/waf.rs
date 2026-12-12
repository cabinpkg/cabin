//! The zone's `block-suspicious-paths` WAF rule
//! (`infra/core/rules/block-suspicious-paths.txt`, the expression Terraform
//! sends), run by Cloudflare's own Rules-language engine. Package names and
//! versions can look like an exploit path (`wp-` names, `1.0.0-rc.php`
//! versions), so the rule must let every registry path that carries one
//! through and keep blocking the scanner paths. The functions are defined
//! as Cloudflare's Rules language documents them; Cloudflare normalizes the
//! path before the rule runs, which this does not model.

// The functions' signature is wirefilter's function pointer type.
#![expect(clippy::unnecessary_wraps)]

use wirefilter::{
    ExecutionContext, FunctionArgs, LhsValue, Scheme, SchemeBuilder, SimpleFunctionArgKind,
    SimpleFunctionDefinition, SimpleFunctionImpl, SimpleFunctionParam, Type,
};

const RULE: &str = include_str!("../../../infra/core/rules/block-suspicious-paths.txt");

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
    builder
        .add_field("http.request.uri.path", Type::Bytes)
        .unwrap();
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

fn blocked(paths: &[&str]) -> Vec<bool> {
    let scheme = scheme();
    let filter = scheme.parse(RULE).unwrap().compile();
    let field = scheme.get_field("http.request.uri.path").unwrap();
    paths
        .iter()
        .map(|path| {
            let mut ctx = ExecutionContext::new(&scheme);
            ctx.set_field_value(field, *path).unwrap();
            filter.execute(&ctx).unwrap()
        })
        .collect()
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
    assert_eq!(blocked(&paths), vec![false; paths.len()], "{paths:?}");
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
    assert_eq!(blocked(&paths), vec![true; paths.len()], "{paths:?}");
}
