//! Route matching, hostname roles, and path-component validation.
//!
//! Read, OAuth, and session route components are validated here,
//! before any D1 or R2 lookup, so a component that does not parse never
//! reaches storage. [`ApiRoute`] segments are only split.

/// A matched, validated read route. Package identity is always the
/// scoped pair: `scope` is the registry-native namespace entity and
/// `name` the package part of the canonical `<scope>/<name>` name.
#[derive(Debug, PartialEq, Eq)]
pub enum Route<'a> {
    Healthz,
    Config,
    /// `GET /catalog.json`: every package with a verified, non-yanked
    /// version, for the website build
    /// (`docs/remote-registry.md`, "Read routes"); no client reads it.
    Catalog,
    Package {
        scope: &'a str,
        name: &'a str,
    },
    Artifact {
        scope: &'a str,
        name: &'a str,
        version: &'a str,
        revision: &'a str,
    },
}

impl Route<'_> {
    /// Whether the read plane answers a `GET` of this route without a
    /// token. During the private alpha only the health check and
    /// `config.json` are; every other route needs an admitted token
    /// (`docs/remote-registry.md`, "Read routes").
    pub fn is_public(&self) -> bool {
        matches!(self, Route::Healthz | Route::Config)
    }
}

/// Matches `path` (percent-encoded, no query string) against the read
/// routes. Any percent-escape fails the component charsets below, so encoded
/// traversal never parses.
pub fn match_route(path: &str) -> Option<Route<'_>> {
    if path == "/healthz" {
        return Some(Route::Healthz);
    }
    if path == "/config.json" {
        return Some(Route::Config);
    }
    if path == "/catalog.json" {
        return Some(Route::Catalog);
    }
    if let Some(rest) = path.strip_prefix("/packages/") {
        let (scope, name) = rest.split_once('/')?;
        let name = name.strip_suffix(".json")?;
        return (is_valid_scope(scope) && is_valid_name(name))
            .then_some(Route::Package { scope, name });
    }
    if let Some(rest) = path.strip_prefix("/archives/") {
        let (scope, rest) = rest.split_once('/')?;
        let (name, file) = rest.split_once('/')?;
        // The filename embeds the scope (a downloaded archive stays
        // self-identifying outside the directory tree) and ends in the
        // packaging revision, so every published revision has its own
        // stable URL. Stripping the literal `<scope>-<name>-` prefix
        // stays unambiguous even though scopes and names may themselves
        // contain hyphens, because both strings are already fixed by
        // the directory segments. The revision split takes the last
        // `-`: a valid revision (16 hex characters) contains none, so
        // any hyphen in a pre-release version lies to its left.
        let stem = file
            .strip_prefix(scope)?
            .strip_prefix('-')?
            .strip_prefix(name)?
            .strip_prefix('-')?
            .strip_suffix(".zip")?;
        let (version, revision) = stem.rsplit_once('-')?;
        return (is_valid_scope(scope)
            && is_valid_name(name)
            && is_valid_version(version)
            && is_valid_revision(revision))
        .then_some(Route::Artifact {
            scope,
            name,
            version,
            revision,
        });
    }
    None
}

/// A matched write (API) route. Unlike the read routes, the `scope` /
/// `name` / `version` segments are only split here, not validated:
/// publish validates them as part of its documented `400` sequence
/// (`crate::publish`), and yank and the admin verdict answer unknown
/// triples with an ordinary authenticated 404 straight from D1 (behind
/// the scope-membership gate, for yank). No segment ever becomes a path
/// or storage key by itself.
#[derive(Debug, PartialEq, Eq)]
pub enum ApiRoute<'a> {
    /// `GET /api/v1/packages?q=<text>&limit=<n>`: package search
    /// (`crate::search`), which validates the query string.
    Search,
    Publish {
        scope: &'a str,
        name: &'a str,
        version: &'a str,
    },
    Yank {
        scope: &'a str,
        name: &'a str,
        version: &'a str,
    },
    /// `GET /api/v1/admin/versions?status=...`: the verifier's listing.
    AdminVersions,
    /// `GET /api/v1/admin/packages`: the corpus for the verifier's
    /// name advisories (`docs/remote-registry.md`, "Admin API (scope
    /// `verify`)").
    AdminPackages,
    /// `PATCH /api/v1/admin/versions/<scope>/<name>/<version>`: a verdict.
    AdminVerdict {
        scope: &'a str,
        name: &'a str,
        version: &'a str,
    },
    /// `GET /api/v1/admin/governor`: the governor's usage snapshot for
    /// the operator (`README.md`, "The cost governor").
    AdminGovernor,
    /// `GET /api/v1/admin/cron`: what the cron's alert and delivery
    /// passes last recorded, for the check that runs outside it
    /// (`README.md`, "Alerts").
    AdminCron,
    /// [`TRUSTPUB_TOKENS_PATH`]: `PUT` exchanges a GitHub Actions OIDC
    /// JWT for a short-lived `trustpub` token (a Bearer-plane route
    /// exempt from token auth - the JWT in the body is the
    /// credential), `DELETE` revokes the presented token.
    TrustPubTokens,
    /// [`SESSION_TOKENS_PATH`]: `PUT` trades a GitHub access token for
    /// a short-lived `session` token (auth-exempt like the trustpub
    /// exchange - the GitHub token in the body is the credential),
    /// `DELETE` revokes the presented token.
    SessionTokens,
}

/// The trusted-publishing token endpoint. The glue dispatches the
/// unauthenticated `PUT` exchange on this exact path before the Bearer
/// plane's credential check.
pub const TRUSTPUB_TOKENS_PATH: &str = "/api/v1/trusted_publishing/tokens";

/// The login-session token endpoint, dispatched like
/// [`TRUSTPUB_TOKENS_PATH`]: the unauthenticated `PUT` mint runs before
/// the Bearer plane's credential check.
pub const SESSION_TOKENS_PATH: &str = "/api/v1/sessions/tokens";

/// Matches `path` against the API routes: the search
/// `/api/v1/packages`, `/api/v1/packages/<scope>/<name>/<version>`,
/// `/api/v1/packages/<scope>/<name>/<version>/yank`, the
/// trusted-publishing [`TRUSTPUB_TOKENS_PATH`], the login-session
/// [`SESSION_TOKENS_PATH`], and the admin
/// plane's `/api/v1/admin/versions[/<scope>/<name>/<version>]`,
/// `/api/v1/admin/packages`, `/api/v1/admin/governor`, and
/// `/api/v1/admin/cron`.
pub fn match_api_route(path: &str) -> Option<ApiRoute<'_>> {
    if path == TRUSTPUB_TOKENS_PATH {
        return Some(ApiRoute::TrustPubTokens);
    }
    if path == SESSION_TOKENS_PATH {
        return Some(ApiRoute::SessionTokens);
    }
    if path == "/api/v1/packages" {
        return Some(ApiRoute::Search);
    }
    if path == "/api/v1/admin/packages" {
        return Some(ApiRoute::AdminPackages);
    }
    if path == "/api/v1/admin/governor" {
        return Some(ApiRoute::AdminGovernor);
    }
    if path == "/api/v1/admin/cron" {
        return Some(ApiRoute::AdminCron);
    }
    if let Some(rest) = path.strip_prefix("/api/v1/admin/versions") {
        if rest.is_empty() {
            return Some(ApiRoute::AdminVersions);
        }
        let (scope, name, version) = split_version_path(rest.strip_prefix('/')?)?;
        return Some(ApiRoute::AdminVerdict {
            scope,
            name,
            version,
        });
    }
    let rest = path.strip_prefix("/api/v1/packages/")?;
    if let Some((scope, name, version)) = split_version_path(rest) {
        return Some(ApiRoute::Publish {
            scope,
            name,
            version,
        });
    }
    let (scope, name, version) = split_version_path(rest.strip_suffix("/yank")?)?;
    Some(ApiRoute::Yank {
        scope,
        name,
        version,
    })
}

/// Splits `<scope>/<name>/<version>`, three segments that are not empty.
fn split_version_path(path: &str) -> Option<(&str, &str, &str)> {
    let (scope, rest) = path.split_once('/')?;
    let (name, version) = rest.split_once('/')?;
    let whole =
        !scope.is_empty() && !name.is_empty() && !version.is_empty() && !version.contains('/');
    whole.then_some((scope, name, version))
}

/// A matched OAuth (browser-plane) route, served on the website origin
/// only, under `/api/auth/`. These never accept bearer tokens, and the
/// data routes above never accept the session cookie.
#[derive(Debug, PartialEq, Eq)]
pub enum WebRoute<'a> {
    Login,
    /// `GET /api/auth/callback`: the one OAuth callback. The sealed
    /// state cookie, not the path, says which flow is returning.
    Callback,
    /// `GET /api/auth/claim/<scope>`: start a scope claim's dedicated
    /// OAuth roundtrip. The scope is validated here, before a cookie is
    /// minted or a redirect built.
    Claim {
        scope: &'a str,
    },
}

/// Matches `path` against the OAuth routes. The website dispatch asks
/// this first, so these paths never reach the Bearer handler that owns
/// the rest of `/api/`; anything else under `/api/auth/` does, and is
/// refused there like any unknown API path.
pub fn match_web_route(path: &str) -> Option<WebRoute<'_>> {
    match path.strip_prefix("/api/auth")? {
        "/login" => Some(WebRoute::Login),
        "/callback" => Some(WebRoute::Callback),
        rest => {
            let scope = rest.strip_prefix("/claim/")?;
            is_valid_scope(scope).then_some(WebRoute::Claim { scope })
        }
    }
}

/// Where the OAuth callback sends the browser after a successful
/// sign-in and on a refused one, and after a granted and a refused
/// claim. All are relative paths rendered by the website; they are never
/// derived from request input, so the callback cannot be turned into an
/// open redirect. Each keeps the trailing slash the
/// website serves its pages under, which saves the browser a second hop.
pub const POST_LOGIN_REDIRECT: &str = "/dashboard/";
pub const LOGIN_DENIED_REDIRECT: &str = "/login/denied/";
/// The sign-up account-age refusal ([`crate::signup`]) is the one
/// refusal that names its reason: this prefix is completed by the
/// first eligible UTC date - server-computed, digits and hyphens
/// only, never request input.
pub const LOGIN_DENIED_ACCOUNT_AGE_PREFIX: &str = "/login/denied/?reason=account-age&eligible=";
pub const CLAIM_GRANTED_REDIRECT: &str = "/dashboard/?claim=granted";
pub const CLAIM_DENIED_REDIRECT: &str = "/dashboard/?claim=denied";
/// The website's page for one package the signed-in account can see,
/// completed by the package's `<scope>%2F<name>`
/// (`website/src/lib/constants.ts`, `ACCOUNT_URLS.package`).
pub const PACKAGE_PAGE_PREFIX: &str = "/dashboard/package?name=";

/// The website's page on scopes: the invitation mail's link.
pub const SCOPES_DOC_PATH: &str = "/docs/remote-registry/#scopes";

/// A matched session-plane route: the JSON user API under
/// `/api/v1/user`, session-cookie authenticated on the website origin.
/// This subtree is session-only; every other `/api/v1/` path is
/// Bearer-only ([`is_session_path`] draws the line).
#[derive(Debug, PartialEq, Eq)]
pub enum SessionRoute<'a> {
    /// `GET /api/v1/user`: who the session belongs to.
    User,
    /// `GET /api/v1/user/usage`: usage and quotas.
    Usage,
    /// `GET /api/v1/user/packages`: the user's packages and the
    /// verification/yanked state of every version.
    Packages,
    /// `GET /api/v1/user/source/<scope>/<name>/<version>`: a ranged
    /// read of a **verified** version's archive for the website's
    /// source viewer. Any verified version is readable, so the route
    /// deliberately does not nest under `/api/v1/user/packages` (the
    /// created-packages listing), where it would read as
    /// ownership-scoped; the `/api/v1/user` prefix is where the session
    /// cookie's `Path` sends it, nothing more.
    PackageSource {
        scope: &'a str,
        name: &'a str,
        version: &'a str,
    },
    /// `GET /api/v1/user/search?q=<term>`: substring search over the
    /// packages with a verified version, for the dashboard.
    /// The query string is parsed and validated by the handler, not
    /// here - route matching sees the bare path only.
    Search,
    /// `GET /api/v1/user/package/<scope>/<name>`: one visible
    /// package's verified versions and its newest version's
    /// dependencies. `package` (singular - any one visible package)
    /// deliberately does not nest under `/api/v1/user/packages`, the
    /// created-packages listing, for the same reason as
    /// [`SessionRoute::PackageSource`]: it is not ownership-scoped.
    PackageDetail { scope: &'a str, name: &'a str },
    /// `GET /api/v1/user/package/<scope>/<name>/reverse-dependencies`:
    /// the visible packages with a verified version depending on the
    /// target package.
    ReverseDependencies { scope: &'a str, name: &'a str },
    /// `GET /api/v1/user/scopes/<scope>/members` lists a scope's
    /// members.
    ScopeMembers { scope: &'a str },
    /// `POST /api/v1/user/scopes/<scope>/members/<github_id>/remove`.
    RemoveScopeMember { scope: &'a str, github_id: i64 },
    /// `GET /api/v1/user/scopes/<scope>/invitations` lists a scope's
    /// open invitations, `POST` sends one.
    ScopeInvitations { scope: &'a str },
    /// `POST /api/v1/user/scopes/<scope>/invitations/<github_id>/revoke`.
    RevokeScopeInvitation { scope: &'a str, github_id: i64 },
    /// `GET /api/v1/user/scopes/<scope>/history`.
    ScopeHistory { scope: &'a str },
    /// `GET /api/v1/user/invitations`: the invitations the session's
    /// account can accept.
    Invitations,
    /// `POST /api/v1/user/invitations/<scope>/accept`.
    AcceptInvitation { scope: &'a str },
    /// `POST /api/v1/user/invitations/<scope>/decline`.
    DeclineInvitation { scope: &'a str },
    /// `POST /api/v1/user/logout`: revoke the cookie's session row and
    /// clear the cookie.
    Logout,
}

/// Matches `path` against the session routes. Scopes (the scope
/// grammar), package names and versions (the read-plane grammars, like
/// [`match_route`] - the source route's components become an R2-backed
/// read), and GitHub ids (numeric) are validated here before they reach
/// a D1 query.
pub fn match_session_route(path: &str) -> Option<SessionRoute<'_>> {
    match path {
        "/api/v1/user" => Some(SessionRoute::User),
        "/api/v1/user/usage" => Some(SessionRoute::Usage),
        "/api/v1/user/packages" => Some(SessionRoute::Packages),
        "/api/v1/user/search" => Some(SessionRoute::Search),
        "/api/v1/user/logout" => Some(SessionRoute::Logout),
        "/api/v1/user/invitations" => Some(SessionRoute::Invitations),
        _ => {
            if let Some(rest) = path.strip_prefix("/api/v1/user/invitations/") {
                let (scope, answer) = rest.split_once('/')?;
                if !is_valid_scope(scope) {
                    return None;
                }
                return match answer {
                    "accept" => Some(SessionRoute::AcceptInvitation { scope }),
                    "decline" => Some(SessionRoute::DeclineInvitation { scope }),
                    _ => None,
                };
            }
            if let Some(rest) = path.strip_prefix("/api/v1/user/package/") {
                let (scope, rest) = rest.split_once('/')?;
                // A package legitimately named `reverse-dependencies`
                // stays addressable: the suffix strip requires the
                // extra `/` segment, so the bare name never strips.
                let (name, reverse) = match rest.strip_suffix("/reverse-dependencies") {
                    Some(name) => (name, true),
                    None => (rest, false),
                };
                return (is_valid_scope(scope) && is_valid_name(name)).then_some(if reverse {
                    SessionRoute::ReverseDependencies { scope, name }
                } else {
                    SessionRoute::PackageDetail { scope, name }
                });
            }
            if let Some(rest) = path.strip_prefix("/api/v1/user/source/") {
                let (scope, rest) = rest.split_once('/')?;
                let (name, version) = rest.split_once('/')?;
                // An extra segment lands in `version` and fails the
                // grammar (`/` is outside its charset).
                return (is_valid_scope(scope) && is_valid_name(name) && is_valid_version(version))
                    .then_some(SessionRoute::PackageSource {
                        scope,
                        name,
                        version,
                    });
            }
            if let Some(rest) = path.strip_prefix("/api/v1/user/scopes/") {
                let (scope, rest) = rest.split_once('/')?;
                if !is_valid_scope(scope) {
                    return None;
                }
                match rest {
                    "members" => return Some(SessionRoute::ScopeMembers { scope }),
                    "invitations" => return Some(SessionRoute::ScopeInvitations { scope }),
                    "history" => return Some(SessionRoute::ScopeHistory { scope }),
                    _ => {}
                }
                if let Some(rest) = rest.strip_prefix("members/") {
                    let github_id = canonical_github_id(rest.strip_suffix("/remove")?)?;
                    return Some(SessionRoute::RemoveScopeMember { scope, github_id });
                }
                let id = rest.strip_prefix("invitations/")?.strip_suffix("/revoke")?;
                let github_id = canonical_github_id(id)?;
                return Some(SessionRoute::RevokeScopeInvitation { scope, github_id });
            }
            None
        }
    }
}

/// A GitHub id in the canonical decimal form ids are stored as: a
/// zero-padded spelling would dodge exact matches.
fn canonical_github_id(id: &str) -> Option<i64> {
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    id.parse::<i64>()
        .ok()
        .filter(|parsed| parsed.to_string() == id)
}

/// Whether `path` lies in the session-only `/api/v1/user` subtree. The
/// glue routes the whole subtree to the session plane, so a bearer token
/// can never reach it - and a session cookie never reaches the rest of
/// `/api/`.
pub fn is_session_path(path: &str) -> bool {
    path == "/api/v1/user" || path.starts_with("/api/v1/user/")
}

/// The stats plane's registry-wide totals, served to an admitted bearer
/// caller like the rest of the plane.
pub const STATS_PATH: &str = "/api/v1/stats";

/// A route of the stats plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatsRoute<'a> {
    /// `GET /api/v1/stats`.
    Summary,
    /// `GET /api/v1/stats/packages/<scope>/<name>`.
    Package { scope: &'a str, name: &'a str },
}

/// Matches `path` against the stats plane's routes.
pub fn match_stats_route(path: &str) -> Option<StatsRoute<'_>> {
    if path == STATS_PATH {
        return Some(StatsRoute::Summary);
    }
    let (scope, name) = path
        .strip_prefix("/api/v1/stats/packages/")?
        .split_once('/')?;
    (is_valid_scope(scope) && is_valid_name(name)).then_some(StatsRoute::Package { scope, name })
}

/// Whether `path` lies in the `/api/v1/stats` subtree. Like
/// [`is_session_path`], the whole subtree answers as its own plane once
/// the caller is authenticated - unknown paths under it are 404s, never
/// an API route's answer.
pub fn is_stats_path(path: &str) -> bool {
    path == STATS_PATH || path.starts_with("/api/v1/stats/")
}

/// The role a hostname serves: one role per hostname, dispatched on the
/// Host header. Unknown hosts get the registry role - the deny-by-default
/// plane where everything but the machine read routes is a uniform 401 -
/// so a stray hostname can never expose the browser plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The machine read plane only: `/config.json`, `/catalog.json`,
    /// `/packages/*`, `/archives/*`, `/healthz`.
    Registry,
    /// The website origin: `/api/*` - the OAuth routes under
    /// `/api/auth/`, the Bearer mutation routes, the session user API,
    /// and the stats.
    Website,
}

/// Which [`Role`] serves a request, from its Host header (no port) and
/// the host of the `WEB_ORIGIN` env var.
pub fn role_for_host(host: &str, web_host: &str) -> Role {
    if !web_host.is_empty() && host.eq_ignore_ascii_case(web_host) {
        Role::Website
    } else {
        Role::Registry
    }
}

/// Strips the `:port` suffix from a Host header value, keeping IPv6
/// bracket forms intact. The dispatch compares hostnames only: the edge
/// terminates TLS on standard ports, and local `wrangler dev` runs both
/// roles on one port.
pub fn host_without_port(host: &str) -> &str {
    if host.starts_with('[')
        && let Some(end) = host.find(']')
    {
        return &host[..=end];
    }
    host.rsplit_once(':').map_or(host, |(name, _)| name)
}

/// Scope names are restricted to `[a-z0-9]([a-z0-9-]*[a-z0-9])?`, at most
/// 39 characters, before they become path or key components. The grammar
/// is GitHub-login-compatible on purpose: a scope is claimed by proving
/// control of the same-named GitHub account (logins are lowercased at
/// claim time), so every claimable login must fit. It is deliberately a
/// small superset (GitHub also forbids consecutive hyphens):
/// claimability is proved by the claim flow's account-control check,
/// not by the charset, and an unclaimable string can never gain members,
/// so it answers the write plane's uniform 403 forever.
pub fn is_valid_scope(scope: &str) -> bool {
    !scope.is_empty()
        && scope.len() <= 39
        && scope
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !scope.starts_with('-')
        && !scope.ends_with('-')
}

/// Package names are restricted to `^[a-z0-9][a-z0-9_-]*$` - the publish
/// grammar - before they become path or key components, so the read and
/// write planes accept exactly the same names.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// A valid version is `SemVer` without build metadata, the grammar
/// publish enforces (`crate::publish::validate_metadata`), so the read
/// plane accepts exactly the versions the write plane can create:
/// registry versions are plain upstream versions - the packaging axis
/// is the revision id, never a `+` suffix. `SemVer`'s charset
/// (`[0-9A-Za-z.-]` once `+` is refused) keeps every accepted version
/// path- and key-safe.
pub fn is_valid_version(version: &str) -> bool {
    semver::Version::parse(version).is_ok_and(|parsed| parsed.build.is_empty())
}

/// A valid packaging-revision id is exactly 16 lowercase hex
/// characters - the leading prefix of the archive checksum. Mirrors
/// the client's `cabin_core::registry::is_valid_packaging_revision`
/// (the Worker does not depend on the Cabin crates).
pub fn is_valid_revision(revision: &str) -> bool {
    revision.len() == 16
        && revision
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_read_routes_and_healthz() {
        assert_eq!(match_route("/healthz"), Some(Route::Healthz));
        assert_eq!(match_route("/config.json"), Some(Route::Config));
        assert_eq!(match_route("/catalog.json"), Some(Route::Catalog));
        assert_eq!(
            match_route("/packages/fmtlib/fmt.json"),
            Some(Route::Package {
                scope: "fmtlib",
                name: "fmt"
            })
        );
        assert_eq!(
            match_route("/archives/fmtlib/fmt/fmtlib-fmt-10.2.1-0123456789abcdef.zip"),
            Some(Route::Artifact {
                scope: "fmtlib",
                name: "fmt",
                version: "10.2.1",
                revision: "0123456789abcdef"
            })
        );
        // Hyphens in the scope, the name, and a pre-release version
        // stay unambiguous: the filename prefix is matched against the
        // directory segments, and the revision is the fixed-width
        // hex tail.
        assert_eq!(
            match_route(
                "/archives/my-org/my_pkg-2/my-org-my_pkg-2-1.0.0-rc.1-00112233aabbccdd.zip"
            ),
            Some(Route::Artifact {
                scope: "my-org",
                name: "my_pkg-2",
                version: "1.0.0-rc.1",
                revision: "00112233aabbccdd"
            })
        );
        // Build metadata never parses: registry versions are plain
        // upstream versions.
        assert_eq!(
            match_route("/archives/fmtlib/fmt/fmtlib-fmt-10.2.1+cabin.1-00112233aabbccdd.zip"),
            None
        );
        // A missing or malformed revision tail never parses.
        assert_eq!(
            match_route("/archives/fmtlib/fmt/fmtlib-fmt-10.2.1.zip"),
            None
        );
        assert_eq!(
            match_route("/archives/fmtlib/fmt/fmtlib-fmt-10.2.1-ABCD.zip"),
            None
        );
        for revision in [
            "00112233aabbccd",
            "00112233aabbccdde",
            "00112233AABBCCDD",
            "00112233aabbccdg",
        ] {
            let path = format!("/archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{revision}.zip");
            assert_eq!(match_route(&path), None, "{revision}");
        }
    }

    #[test]
    fn rejects_unknown_paths() {
        for path in [
            "/",
            "",
            "/config.json/",
            "/packages/fmt.json",
            "/packages/fmtlib/fmt",
            "/packages/fmtlib/fmt.json.json/",
            "/packages/fmtlib/.json",
            "/packages/fmtlib/extra/fmt.json",
            "/archives/fmtlib",
            "/archives/fmtlib/fmt",
            "/archives/fmtlib/fmt/",
            "/archives/fmt/fmt-10.2.1-00112233aabbccdd.zip",
            "/archives/fmtlib/fmt/fmtlib-fmt-10.2.1-00112233aabbccdd.tar",
            "/archives/fmtlib/fmt/fmtlib-fmt-10.2.1-00112233aabbccdd.zip/extra",
            "/index.html",
        ] {
            assert_eq!(match_route(path), None, "path: {path:?}");
        }
    }

    #[test]
    fn rejects_artifact_filenames_disagreeing_with_the_directory() {
        // The filename must embed exactly `<scope>-<name>-`; any other
        // prefix - another scope, another name, or a bare name - fails
        // parsing before any lookup.
        for path in [
            "/archives/fmtlib/fmt/fmt-10.2.1-00112233aabbccdd.zip",
            "/archives/fmtlib/fmt/other-fmt-10.2.1-00112233aabbccdd.zip",
            "/archives/fmtlib/fmt/fmtlib-other-10.2.1-00112233aabbccdd.zip",
            "/archives/fmtlib/fmt/fmtlibfmt-10.2.1-00112233aabbccdd.zip",
            "/archives/my-org/pkg/my-org-2-pkg-1.0.0-00112233aabbccdd.zip",
        ] {
            assert_eq!(match_route(path), None, "path: {path:?}");
        }
    }

    #[test]
    fn rejects_invalid_path_components() {
        // Uppercase, dots, traversal, and percent-escapes never parse -
        // in either segment.
        for path in [
            "/packages/fmtlib/Fmt.json",
            "/packages/Fmtlib/fmt.json",
            "/packages/fmt.lib/fmt.json",
            "/packages/fmt_lib/fmt.json",
            "/packages/-fmtlib/fmt.json",
            "/packages/fmtlib-/fmt.json",
            "/packages/fmtlib/fmt..json",
            "/packages/fmtlib/..%2fescape.json",
            "/packages/..%2fescape/fmt.json",
            "/packages/fmtlib/fmt%2e.json",
            "/archives/../fmt/..-fmt-1.0.0-00112233aabbccdd.zip",
            "/archives/fmtlib/../fmtlib-..-1.0.0-00112233aabbccdd.zip",
            "/archives/fmtlib/fmt/fmtlib-fmt-1.0-00112233aabbccdd.zip",
            "/archives/fmtlib/fmt/fmtlib-fmt-1.0.0.0-00112233aabbccdd.zip",
            "/archives/fmtlib/fmt/fmtlib-fmt-v1.0.0-00112233aabbccdd.zip",
            "/archives/fmtlib/fmt/fmtlib-fmt-1.0.x-00112233aabbccdd.zip",
            "/archives/fmtlib/fmt/fmtlib-fmt-1.0.0%2f-00112233aabbccdd.zip",
        ] {
            assert_eq!(match_route(path), None, "path: {path:?}");
        }
    }

    #[test]
    fn matches_the_package_api_routes() {
        assert_eq!(match_api_route("/api/v1/packages"), Some(ApiRoute::Search));
        assert_eq!(
            match_api_route("/api/v1/packages/fmtlib/fmt/10.2.1"),
            Some(ApiRoute::Publish {
                scope: "fmtlib",
                name: "fmt",
                version: "10.2.1"
            })
        );
        assert_eq!(
            match_api_route("/api/v1/packages/fmtlib/fmt/10.2.1/yank"),
            Some(ApiRoute::Yank {
                scope: "fmtlib",
                name: "fmt",
                version: "10.2.1"
            })
        );
        // A version named like the action is still a version.
        assert_eq!(
            match_api_route("/api/v1/packages/fmtlib/fmt/yank"),
            Some(ApiRoute::Publish {
                scope: "fmtlib",
                name: "fmt",
                version: "yank"
            })
        );
        assert_eq!(
            match_api_route("/api/v1/packages/fmtlib/fmt/yank/yank"),
            Some(ApiRoute::Yank {
                scope: "fmtlib",
                name: "fmt",
                version: "yank"
            })
        );
        // Segments are split, not validated: garbage still routes and
        // fails later with the documented status.
        assert_eq!(
            match_api_route("/api/v1/packages/Fmtlib/Fmt/not-semver"),
            Some(ApiRoute::Publish {
                scope: "Fmtlib",
                name: "Fmt",
                version: "not-semver"
            })
        );
    }

    #[test]
    fn matches_the_web_routes() {
        assert_eq!(match_web_route("/api/auth/login"), Some(WebRoute::Login));
        assert_eq!(
            match_web_route("/api/auth/callback"),
            Some(WebRoute::Callback)
        );
        assert_eq!(
            match_web_route("/api/auth/claim/fmtlib"),
            Some(WebRoute::Claim { scope: "fmtlib" })
        );
        assert_eq!(
            match_web_route("/api/auth/claim/my-org"),
            Some(WebRoute::Claim { scope: "my-org" })
        );
        // A claim of the scope "callback" or "login" is its own route.
        assert_eq!(
            match_web_route("/api/auth/claim/callback"),
            Some(WebRoute::Claim { scope: "callback" })
        );
    }

    #[test]
    fn rejects_malformed_web_paths() {
        // The pre-move paths are gone on purpose: the pre-1.0
        // no-deprecation convention means no redirect shim either.
        for path in [
            "/",
            "/login",
            "/callback",
            "/callback/claim",
            "/claim/fmtlib",
            "/me",
            "/api/auth",
            "/api/auth/",
            "/api/authlogin",
            "/api/auth/login/",
            "/api/auth/callback/",
            "/api/auth/callback/claim",
            "/api/auth/claim",
            "/api/auth/claim/",
            "/api/auth/claim/Fmtlib",
            "/api/auth/claim/fmt.lib",
            "/api/auth/claim/-fmtlib",
            "/api/auth/claim/fmtlib/extra",
            "/api/auth/claim/..%2fescape",
            "/api/v1/auth/login",
        ] {
            assert_eq!(match_web_route(path), None, "path: {path:?}");
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one assertion per route
    fn matches_the_session_routes() {
        assert_eq!(
            match_session_route("/api/v1/user"),
            Some(SessionRoute::User)
        );
        assert_eq!(
            match_session_route("/api/v1/user/usage"),
            Some(SessionRoute::Usage)
        );
        assert_eq!(
            match_session_route("/api/v1/user/packages"),
            Some(SessionRoute::Packages)
        );
        assert_eq!(
            match_session_route("/api/v1/user/logout"),
            Some(SessionRoute::Logout)
        );
        assert_eq!(
            match_session_route("/api/v1/user/scopes/fmtlib/members"),
            Some(SessionRoute::ScopeMembers { scope: "fmtlib" })
        );
        assert_eq!(
            match_session_route("/api/v1/user/scopes/my-org/members/26405363/remove"),
            Some(SessionRoute::RemoveScopeMember {
                scope: "my-org",
                github_id: 26_405_363
            })
        );
        assert_eq!(
            match_session_route("/api/v1/user/scopes/fmtlib/invitations"),
            Some(SessionRoute::ScopeInvitations { scope: "fmtlib" })
        );
        assert_eq!(
            match_session_route("/api/v1/user/scopes/my-org/invitations/26405363/revoke"),
            Some(SessionRoute::RevokeScopeInvitation {
                scope: "my-org",
                github_id: 26_405_363
            })
        );
        assert_eq!(
            match_session_route("/api/v1/user/scopes/fmtlib/history"),
            Some(SessionRoute::ScopeHistory { scope: "fmtlib" })
        );
        assert_eq!(
            match_session_route("/api/v1/user/invitations"),
            Some(SessionRoute::Invitations)
        );
        assert_eq!(
            match_session_route("/api/v1/user/invitations/fmtlib/accept"),
            Some(SessionRoute::AcceptInvitation { scope: "fmtlib" })
        );
        assert_eq!(
            match_session_route("/api/v1/user/invitations/fmtlib/decline"),
            Some(SessionRoute::DeclineInvitation { scope: "fmtlib" })
        );
        assert_eq!(
            match_session_route("/api/v1/user/source/fmtlib/fmt/10.2.1"),
            Some(SessionRoute::PackageSource {
                scope: "fmtlib",
                name: "fmt",
                version: "10.2.1"
            })
        );
        assert_eq!(
            match_session_route("/api/v1/user/source/my-org/my_pkg-2/1.0.0-rc.1"),
            Some(SessionRoute::PackageSource {
                scope: "my-org",
                name: "my_pkg-2",
                version: "1.0.0-rc.1"
            })
        );
        // Build metadata never parses here either.
        assert_eq!(
            match_session_route("/api/v1/user/source/my-org/my_pkg-2/1.0.0-rc.1+b.5"),
            None
        );
        assert_eq!(
            match_session_route("/api/v1/user/search"),
            Some(SessionRoute::Search)
        );
        assert_eq!(
            match_session_route("/api/v1/user/package/fmtlib/fmt"),
            Some(SessionRoute::PackageDetail {
                scope: "fmtlib",
                name: "fmt"
            })
        );
        assert_eq!(
            match_session_route("/api/v1/user/package/fmtlib/fmt/reverse-dependencies"),
            Some(SessionRoute::ReverseDependencies {
                scope: "fmtlib",
                name: "fmt"
            })
        );
        // A package genuinely named `reverse-dependencies` is a detail
        // route, and its own reverse-dependencies route still parses.
        assert_eq!(
            match_session_route("/api/v1/user/package/my-org/reverse-dependencies"),
            Some(SessionRoute::PackageDetail {
                scope: "my-org",
                name: "reverse-dependencies"
            })
        );
        assert_eq!(
            match_session_route(
                "/api/v1/user/package/my-org/reverse-dependencies/reverse-dependencies"
            ),
            Some(SessionRoute::ReverseDependencies {
                scope: "my-org",
                name: "reverse-dependencies"
            })
        );
    }

    #[test]
    fn rejects_malformed_session_paths() {
        for path in [
            "/",
            "/api/v1/user/",
            "/api/v1/user/tokens",
            "/api/v1/user/tokens/abc/revoke",
            "/api/v1/user/packages/",
            "/api/v1/user/packages/fmt",
            "/api/v1/user/packages/fmtlib/fmt/10.2.1",
            "/api/v1/user/source",
            "/api/v1/user/source/",
            "/api/v1/user/source/fmtlib",
            "/api/v1/user/source/fmtlib/fmt",
            "/api/v1/user/source/fmtlib/fmt/",
            "/api/v1/user/source/fmtlib/fmt/10.2.1/extra",
            "/api/v1/user/source/Fmtlib/fmt/10.2.1",
            "/api/v1/user/source/fmtlib/Fmt/10.2.1",
            "/api/v1/user/source/fmtlib/fmt/v10.2.1",
            "/api/v1/user/source/fmtlib/fmt/10.2.1%2f",
            "/api/v1/user/source/fmtlib//10.2.1",
            "/api/v1/user/source//fmt/10.2.1",
            "/api/v1/user/search/",
            "/api/v1/user/search/extra",
            "/api/v1/user/package",
            "/api/v1/user/package/",
            "/api/v1/user/package/fmtlib",
            "/api/v1/user/package/fmtlib/",
            "/api/v1/user/package/Fmtlib/fmt",
            "/api/v1/user/package/fmtlib/Fmt",
            "/api/v1/user/package/fmt.lib/fmt",
            "/api/v1/user/package//fmt",
            "/api/v1/user/package/fmtlib/fmt/extra",
            "/api/v1/user/package/fmtlib/fmt/reverse-dependencies/",
            "/api/v1/user/package/fmtlib/fmt/reverse-dependencies/extra",
            "/api/v1/user/package/fmtlib//reverse-dependencies",
            "/api/v1/user/logout/",
            "/api/v1/users",
            "/api/v1/user/scopes",
            "/api/v1/user/scopes/",
            "/api/v1/user/scopes/fmtlib",
            "/api/v1/user/scopes/fmtlib/",
            "/api/v1/user/scopes/fmtlib/members/",
            "/api/v1/user/scopes/Fmtlib/members",
            "/api/v1/user/scopes/fmt.lib/members",
            "/api/v1/user/scopes//members",
            "/api/v1/user/scopes/fmtlib/members/26405363",
            "/api/v1/user/scopes/fmtlib/members//remove",
            "/api/v1/user/scopes/fmtlib/members/abc/remove",
            "/api/v1/user/scopes/fmtlib/members/-1/remove",
            "/api/v1/user/scopes/fmtlib/members/007/remove",
            "/api/v1/user/scopes/fmtlib/members/99999999999999999999/remove",
            "/api/v1/user/scopes/fmtlib/members/1/remove/extra",
            "/api/v1/user/scopes/fmtlib/invitations/",
            "/api/v1/user/scopes/fmtlib/invitations/1",
            "/api/v1/user/scopes/fmtlib/invitations/007/revoke",
            "/api/v1/user/scopes/fmtlib/invitations/1/remove",
            "/api/v1/user/scopes/fmtlib/history/extra",
            "/api/v1/user/invitations/",
            "/api/v1/user/invitations/fmtlib",
            "/api/v1/user/invitations/Fmtlib/accept",
            "/api/v1/user/invitations/fmtlib/revoke",
            "/api/v1/user/invitations/fmtlib/accept/extra",
        ] {
            assert_eq!(match_session_route(path), None, "path: {path:?}");
        }
    }

    #[test]
    fn the_session_subtree_never_overlaps_the_bearer_routes() {
        // The route-level plane split: everything under /api/v1/user is
        // session-only and must be invisible to the bearer matcher, and
        // the bearer routes must sit outside the subtree.
        for path in [
            "/api/v1/user",
            "/api/v1/user/usage",
            "/api/v1/user/scopes/fmtlib/members",
            "/api/v1/user/scopes/fmtlib/members/1/remove",
            "/api/v1/user/scopes/fmtlib/invitations/1/revoke",
            "/api/v1/user/invitations/fmtlib/accept",
            "/api/v1/user/source/fmtlib/fmt/10.2.1",
            "/api/v1/user/search",
            "/api/v1/user/package/fmtlib/fmt",
            "/api/v1/user/package/fmtlib/fmt/reverse-dependencies",
            "/api/v1/user/anything/else",
        ] {
            assert!(is_session_path(path), "path: {path:?}");
            assert_eq!(match_api_route(path), None, "path: {path:?}");
        }
        for path in [
            "/api/v1/users",
            "/api/v1/packages/fmt/10.2.1",
            "/api/v1/admin/versions",
        ] {
            assert!(!is_session_path(path), "path: {path:?}");
        }
    }

    #[test]
    fn the_stats_subtree_never_overlaps_the_other_planes() {
        // Everything under /api/v1/stats is the stats plane and must be
        // invisible to the session and bearer matchers - and vice versa.
        for path in [STATS_PATH, "/api/v1/stats/", "/api/v1/stats/anything"] {
            assert!(is_stats_path(path), "path: {path:?}");
            assert!(!is_session_path(path), "path: {path:?}");
            assert_eq!(match_api_route(path), None, "path: {path:?}");
            assert_eq!(match_session_route(path), None, "path: {path:?}");
        }
        for path in [
            "/api/v1/statsx",
            "/api/v1/stat",
            "/api/v1/user",
            "/api/v1/packages/fmtlib/fmt/10.2.1",
            "/",
        ] {
            assert!(!is_stats_path(path), "path: {path:?}");
        }
    }

    #[test]
    fn the_stats_routes_are_the_summary_and_a_package() {
        assert_eq!(match_stats_route(STATS_PATH), Some(StatsRoute::Summary));
        assert_eq!(
            match_stats_route("/api/v1/stats/packages/fmtlib/fmt"),
            Some(StatsRoute::Package {
                scope: "fmtlib",
                name: "fmt"
            })
        );
        for path in [
            "/api/v1/stats/",
            "/api/v1/stats/packages/fmtlib",
            "/api/v1/stats/packages/fmtlib/fmt/",
            "/api/v1/stats/packages/fmtlib/fmt/10.2.1",
            "/api/v1/stats/packages/fmt%6Cib/fmt",
            "/api/v1/stats/packages/../fmt",
        ] {
            assert_eq!(match_stats_route(path), None, "path: {path:?}");
        }
    }

    #[test]
    fn hosts_map_to_exactly_one_role() {
        assert_eq!(role_for_host("cabinpkg.com", "cabinpkg.com"), Role::Website);
        assert_eq!(role_for_host("CABINPKG.COM", "cabinpkg.com"), Role::Website);
        for host in ["registry.cabinpkg.com", "evil.example.com", ""] {
            assert_eq!(
                role_for_host(host, "cabinpkg.com"),
                Role::Registry,
                "host: {host:?}"
            );
        }
        // A missing WEB_ORIGIN host can never grant the website role.
        assert_eq!(role_for_host("", ""), Role::Registry);
    }

    #[test]
    fn host_header_ports_are_stripped() {
        assert_eq!(host_without_port("cabinpkg.com"), "cabinpkg.com");
        assert_eq!(host_without_port("localhost:8787"), "localhost");
        assert_eq!(host_without_port("[::1]:8787"), "[::1]");
        assert_eq!(host_without_port("[::1]"), "[::1]");
        assert_eq!(host_without_port(""), "");
    }

    #[test]
    fn post_login_redirects_are_relative_paths() {
        // The open-redirect guard: every target is a same-origin relative
        // path, never an absolute URL (and never protocol-relative `//`).
        for target in [
            POST_LOGIN_REDIRECT,
            LOGIN_DENIED_REDIRECT,
            LOGIN_DENIED_ACCOUNT_AGE_PREFIX,
            CLAIM_GRANTED_REDIRECT,
            CLAIM_DENIED_REDIRECT,
        ] {
            assert!(target.starts_with('/'), "target: {target:?}");
            assert!(!target.starts_with("//"), "target: {target:?}");
            assert!(!target.contains("://"), "target: {target:?}");
        }
        // The account-age refusal lands on the same page as every other
        // refusal; only its query differs.
        assert!(LOGIN_DENIED_ACCOUNT_AGE_PREFIX.starts_with(LOGIN_DENIED_REDIRECT));
    }

    #[test]
    fn matches_the_admin_routes() {
        assert_eq!(
            match_api_route("/api/v1/admin/versions"),
            Some(ApiRoute::AdminVersions)
        );
        assert_eq!(
            match_api_route("/api/v1/admin/versions/fmtlib/fmt/10.2.1"),
            Some(ApiRoute::AdminVerdict {
                scope: "fmtlib",
                name: "fmt",
                version: "10.2.1"
            })
        );
        // Like publish and yank, segments are split, not validated:
        // garbage routes and 404s from D1.
        assert_eq!(
            match_api_route("/api/v1/admin/versions/Fmtlib/Fmt/not-semver"),
            Some(ApiRoute::AdminVerdict {
                scope: "Fmtlib",
                name: "Fmt",
                version: "not-semver"
            })
        );
        assert_eq!(
            match_api_route("/api/v1/admin/packages"),
            Some(ApiRoute::AdminPackages)
        );
        assert_eq!(
            match_api_route("/api/v1/admin/governor"),
            Some(ApiRoute::AdminGovernor)
        );
        assert_eq!(
            match_api_route("/api/v1/admin/cron"),
            Some(ApiRoute::AdminCron)
        );
        // Exact match only: no subtree grows under it by accident.
        assert_eq!(match_api_route("/api/v1/admin/cron/"), None);
        assert_eq!(match_api_route("/api/v1/admin/governor/"), None);
        assert_eq!(match_api_route("/api/v1/admin/governor/usage"), None);
    }

    #[test]
    fn matches_the_trustpub_tokens_route() {
        assert_eq!(
            match_api_route(TRUSTPUB_TOKENS_PATH),
            Some(ApiRoute::TrustPubTokens)
        );
        assert_eq!(TRUSTPUB_TOKENS_PATH, "/api/v1/trusted_publishing/tokens");
        // Exact match only, like the governor route; and never on the
        // session or stats planes.
        for path in [
            "/api/v1/trusted_publishing",
            "/api/v1/trusted_publishing/",
            "/api/v1/trusted_publishing/tokens/",
            "/api/v1/trusted_publishing/tokens/abc",
            "/api/v1/trusted-publishing/tokens",
        ] {
            assert_eq!(match_api_route(path), None, "path: {path:?}");
        }
        assert!(!is_session_path(TRUSTPUB_TOKENS_PATH));
        assert!(!is_stats_path(TRUSTPUB_TOKENS_PATH));
        assert_eq!(match_session_route(TRUSTPUB_TOKENS_PATH), None);
        assert_eq!(match_web_route(TRUSTPUB_TOKENS_PATH), None);
        assert_eq!(match_route(TRUSTPUB_TOKENS_PATH), None);
    }

    #[test]
    fn matches_the_session_tokens_route() {
        assert_eq!(
            match_api_route(SESSION_TOKENS_PATH),
            Some(ApiRoute::SessionTokens)
        );
        assert_eq!(SESSION_TOKENS_PATH, "/api/v1/sessions/tokens");
        // Exact match only, like the trustpub route; and never on the
        // session-cookie or stats planes.
        for path in [
            "/api/v1/sessions",
            "/api/v1/sessions/",
            "/api/v1/sessions/tokens/",
            "/api/v1/sessions/tokens/abc",
            "/api/v1/session/tokens",
        ] {
            assert_eq!(match_api_route(path), None, "path: {path:?}");
        }
        assert!(!is_session_path(SESSION_TOKENS_PATH));
        assert!(!is_stats_path(SESSION_TOKENS_PATH));
        assert_eq!(match_session_route(SESSION_TOKENS_PATH), None);
        assert_eq!(match_web_route(SESSION_TOKENS_PATH), None);
        assert_eq!(match_route(SESSION_TOKENS_PATH), None);
    }

    #[test]
    fn the_blob_cache_identity_is_not_a_route() {
        // The artifact edge cache keys on a synthetic /__cache URL that
        // must never become servable: on the registry host an unmatched
        // path is the uniform 401 before any cache or data work.
        assert_eq!(match_route("/__cache/blobs/sha256/abcd"), None);
        assert_eq!(match_api_route("/__cache/blobs/sha256/abcd"), None);
    }

    #[test]
    fn rejects_malformed_api_paths() {
        for path in [
            "/api/v1/packages/",
            "/api/v1/packages/fmt",
            "/api/v1/packages/fmt/10.2.1",
            "/api/v1/packages/fmtlib/fmt",
            "/api/v1/packages/fmtlib/fmt/",
            "/api/v1/packages//fmt/10.2.1",
            "/api/v1/packages/fmtlib//10.2.1",
            "/api/v1/packages/fmtlib/fmt/10.2.1/extra",
            "/api/v1/packages/fmtlib/fmt/10.2.1/yank/extra",
            "/api/v1/packages/fmtlib/fmt//yank",
            "/api/v2/packages/fmtlib/fmt/10.2.1",
            "/api/v1/admin/versions/",
            "/api/v1/admin/versions/fmt",
            "/api/v1/admin/versions/fmt/10.2.1",
            "/api/v1/admin/versions/fmtlib/fmt/",
            "/api/v1/admin/versions//fmt/10.2.1",
            "/api/v1/admin/versions/fmtlib//10.2.1",
            "/api/v1/admin/versions/fmtlib/fmt/10.2.1/extra",
            "/api/v1/admin/packages/",
            "/api/v1/admin/packages/fmtlib",
            "/api/v1/admin/other",
        ] {
            assert_eq!(match_api_route(path), None, "path: {path:?}");
        }
    }

    #[test]
    fn name_validation_is_the_documented_charset() {
        for name in ["fmt", "my_pkg", "pkg-2", "0abc"] {
            assert!(is_valid_name(name), "name: {name:?}");
        }
        for name in ["", "Fmt", "pkg.json", "a/b", "a b", "naïve", "_fmt", "-fmt"] {
            assert!(!is_valid_name(name), "name: {name:?}");
        }
    }

    #[test]
    fn scope_validation_is_github_login_compatible() {
        for scope in ["fmtlib", "a", "0", "my-org", "a-b-c", &"x".repeat(39)] {
            assert!(is_valid_scope(scope), "scope: {scope:?}");
        }
        for scope in [
            "",
            "-fmtlib",
            "fmtlib-",
            "fmt_lib",
            "Fmtlib",
            "fmt.lib",
            "a/b",
            "naïve",
            &"x".repeat(40),
        ] {
            assert!(!is_valid_scope(scope), "scope: {scope:?}");
        }
    }

    /// `is_valid_scope` and `is_valid_name` mirror the client's package
    /// grammars (`cabin_core::is_valid_package_scope` and
    /// `is_valid_package_base_name`), so a name the client accepts is
    /// one these routes accept, and vice versa.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn name_grammars_mirror_the_client() {
        let corpus = [
            "",
            "a",
            "0",
            "fmt",
            "pkg-name",
            "pkg_name",
            "pkg123",
            "9pkg",
            "foo--bar",
            "my-org",
            "PKG",
            "Fmt",
            "pkg.name",
            ".pkg",
            "-pkg",
            "_pkg",
            "pkg-",
            "pkg_",
            "a/b",
            "a b",
            "naïve",
            &"x".repeat(39),
            &"x".repeat(40),
        ];
        for value in corpus {
            assert_eq!(
                is_valid_scope(value),
                cabin_core::is_valid_package_scope(value),
                "scope mirror disagrees on {value:?}"
            );
            assert_eq!(
                is_valid_name(value),
                cabin_core::is_valid_package_base_name(value),
                "name mirror disagrees on {value:?}"
            );
        }
    }

    #[test]
    fn version_validation_accepts_plain_semver_shapes_only() {
        for version in ["0.0.0", "10.2.1", "1.0.0-rc.1", "1.0.0-rc.1.2"] {
            assert!(is_valid_version(version), "version: {version:?}");
        }
        for version in [
            "",
            "1",
            "1.0",
            "1.0.0.0",
            "v1.0.0",
            "1..0",
            "1.0.a",
            "1.0.0/x",
            "1.0.0-ü",
            // Full SemVer, not just charset safety: leading zeros,
            // empty pre-release / build suffixes, and zero-padded
            // numeric pre-release identifiers are all invalid.
            "01.2.3",
            "1.2.3-",
            "1.0.0+",
            "1.0.0-01",
            // Build metadata: registry versions are plain upstream
            // versions.
            "1.0.0+build",
            "1.0.0-rc.1+b-2",
            "1.3.1+cabin.1",
        ] {
            assert!(!is_valid_version(version), "version: {version:?}");
        }
    }

    #[test]
    fn revision_validation_requires_sixteen_lowercase_hex() {
        assert!(is_valid_revision("00112233aabbccdd"));
        for revision in [
            "",
            "0011",
            "00112233AABBCCDD",
            "00112233aabbccdd0",
            "0011223_aabbccdd",
            "ghijklmnopqrstuv",
        ] {
            assert!(!is_valid_revision(revision), "revision: {revision:?}");
        }
    }
}
