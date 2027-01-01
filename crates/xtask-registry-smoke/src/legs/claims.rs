//! The session-authenticated surface: the logout CSRF pair, the claim
//! flow end to end against the GitHub mock, membership management, the
//! owner gate's byte-identical 403, and the claim-initiation
//! fetch-metadata gate.
//!
//! The membership legs ride the session cookie the session leg minted,
//! so the cookie arrives as a parameter rather than being re-derived;
//! the logout leg revokes a second seeded session of the same user and
//! checks that cookie survives.  The claim flow carries only fetch
//! metadata and the state cookie its start set.

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::Value;
use xtask_registry_admin::display;

use crate::context::{Base, Smoke};
use crate::legs::notifications::at_daily_limit;
use crate::legs::session::{csrf_headers, expires_in_an_hour, session_cookie, session_request};
use crate::servers::d1;
use crate::step;
use crate::text::{capture, contains, first_line, grep_lines, status_line_is, strip_name, text};

/// The start of a header line that sets the state cookie of a sign-in or
/// a claim.
pub(crate) const STATE_COOKIE: &str = "set-cookie: cabin_oauth_state=";

/// The claim's frozen proof, read straight out of the local
/// database because no route exposes it.
const PROOF_QUERY: &str =
    "SELECT proof_provider, proof_account_id FROM scopes WHERE name = 'smoke'";

/// The whole span.
///
/// # Errors
///
/// The first failed check.
pub fn run(smoke: &mut Smoke, session_cookie: &str) -> Result<()> {
    logout(smoke, session_cookie)?;
    claim_initiation_intent(smoke)?;
    claim_cookie_scope(smoke)?;
    drifted_self_claim(smoke)?;
    self_claim(smoke)?;
    org_claims(smoke)?;
    reserved_scopes(smoke)?;
    permanent_claims(smoke)?;
    unmatched_state(smoke)?;
    members(smoke, session_cookie)?;
    last_owner(smoke, session_cookie)?;
    owner_gate(smoke, session_cookie)
}

/// Logs out a second session of the same user (its own seeded row), so
/// the run's main cookie must survive it.
fn logout(smoke: &mut Smoke, main_cookie: &str) -> Result<()> {
    step("logout requires the csrf pair and clears the session cookie");
    let cookie = &session_cookie(0, "smoke-logout", expires_in_an_hour());
    session_request(smoke, cookie, "POST", "/api/v1/user/logout", 403, &[], None)?;
    smoke.expect_body("X-CSRF-Protection")?;
    // The refused logout revoked nothing.
    session_request(smoke, cookie, "GET", "/api/v1/user", 200, &[], None)?;

    let url = smoke.url(Base::Web, "/api/v1/user/logout");
    let mut headers = vec![("Cookie".to_owned(), cookie.to_owned())];
    headers.extend(csrf_headers());
    smoke.http("POST", &url, &headers, None)?;
    if !contains(&smoke.body, br#""ok":true"#) {
        bail!("logout did not answer ok: {}", capture(&smoke.body));
    }
    let block = text(&smoke.headers).into_owned();
    let logout_cookie = grep_lines(&block, "set-cookie: cabin_session=").join("\n");
    if logout_cookie.is_empty() {
        bail!("logout set no clearing cookie: {}", capture(&smoke.headers));
    }
    if !logout_cookie.contains("Max-Age=0") {
        bail!("logout cookie does not clear: {logout_cookie}");
    }

    step("a logged-out cookie stops authenticating; the user's other session does not");
    session_request(smoke, cookie, "GET", "/api/v1/user", 401, &[], None)?;
    session_request(smoke, main_cookie, "GET", "/api/v1/user", 200, &[], None)?;
    Ok(())
}

/// The fetch-metadata gate on claim initiation.  A refusal must seal
/// nothing - a sealed cookie would leave `/api/auth/callback` reachable
/// with a state the victim's browser is carrying.
fn claim_initiation_intent(smoke: &mut Smoke) -> Result<()> {
    step("starting a claim needs a same-origin or user-typed navigation");
    for site in ["cross-site", "same-site"] {
        refuse_claim_start(smoke, &fetch_metadata(site, "navigate", None), site)?;
    }
    // A same-origin *subresource*: the website prefetches its own links
    // wholesale, so a claim link would seal state on hover.
    let prefetch = fetch_metadata("same-origin", "no-cors", None);
    refuse_claim_start(smoke, &prefetch, "same-origin prefetch")?;
    // A same-origin prerender: a navigation the user may never perform.
    let prerender = fetch_metadata("same-origin", "navigate", Some("prefetch;prerender"));
    refuse_claim_start(smoke, &prerender, "prerender")?;
    // A start without the headers is refused too.  Every other claim
    // start of the run sends them, so only this request checks that.
    refuse_claim_start(smoke, &[], "no fetch metadata")
}

/// One refused claim start: the uniform denial, and no state.  Uses
/// 'statedrift', which is unclaimed and fully grantable in the mock, so
/// nothing but the fetch-metadata gate can be what refused it.
fn refuse_claim_start(smoke: &mut Smoke, headers: &[(String, String)], what: &str) -> Result<()> {
    let url = smoke.url(Base::Web, "/api/auth/claim/statedrift");
    smoke.http("GET", &url, headers, None)?;
    let block = text(&smoke.headers).into_owned();
    let location = location_value(&block);
    if location != "/dashboard/?claim=denied" {
        bail!("a {what} claim start answered '{location}', expected the uniform denial");
    }
    if !state_cookie_value(&block).is_empty() {
        bail!(
            "a {what} claim start sealed a claim-state cookie: {}",
            capture(&smoke.headers)
        );
    }
    Ok(())
}

fn claim_cookie_scope(smoke: &mut Smoke) -> Result<()> {
    step("the claim's state cookie is scoped to the callback");
    let url = smoke.url(Base::Web, "/api/auth/claim/smoke");
    smoke.http("GET", &url, &user_initiated(), None)?;
    let block = text(&smoke.headers).into_owned();
    // The capture keeps each line's trailing CR, which every
    // diagnostic below carries.
    let line = grep_lines(&block, STATE_COOKIE).join("\n");
    if line.is_empty() {
        bail!(
            "/api/auth/claim/smoke set no claim-state cookie: {}",
            capture(&smoke.headers)
        );
    }
    for attribute in [
        "Path=/api/auth/callback",
        "HttpOnly",
        "Secure",
        "SameSite=Lax",
    ] {
        if !line.contains(attribute) {
            bail!("claim-state cookie is missing {attribute}: {line}");
        }
    }
    if line.to_ascii_lowercase().contains("domain=") {
        bail!("the claim-state cookie must be host-only: {line}");
    }
    Ok(())
}

/// With the drift toggle on, `/users/smoke` names account 999 while the
/// authenticated `/user` is account 0; 'smoke' is still unclaimed, so
/// the id-equality binding is the only thing refusing here.
fn drifted_self_claim(smoke: &mut Smoke) -> Result<()> {
    step("a self-claim is refused when /users/<scope> is another account");
    smoke.mock_post("/__drift/on")?;
    claim_scope(smoke, "smoke", "denied")?;
    smoke.mock_post("/__drift/off")
}

/// The mock `/user` answers login 'Smoke'; the grant compares it
/// lowercased.
fn self_claim(smoke: &mut Smoke) -> Result<()> {
    step("a self-claim grants the scope, frozen to the account's numeric id");
    claim_scope(smoke, "smoke", "granted")?;
    let rows = crate::servers::d1_rows(PROOF_QUERY)?;
    let row = rows
        .first()
        .context("the claim did not freeze the numeric proof")?;
    let field = |name: &str| display(row.get(name).unwrap_or(&Value::Null));
    let proof = format!("{}:{}", field("proof_provider"), field("proof_account_id"));
    if proof != "github:0" {
        bail!("the claim did not freeze the numeric proof: {proof}");
    }
    Ok(())
}

/// A plain member, a membership naming a different user than
/// the authenticated one, and a membership naming a different
/// organization than `/users/<scope>` resolves must all refuse.
fn org_claims(smoke: &mut Smoke) -> Result<()> {
    step("an org claim needs an active admin membership bound by numeric ids");
    claim_scope(smoke, "smokeorg", "granted")?;
    claim_scope(smoke, "denyorg", "denied")?;
    claim_scope(smoke, "imposterorg", "denied")?;
    claim_scope(smoke, "swaporg", "denied")
}

/// Both are fully grantable in the mock (like statedrift), so nothing
/// but the name-fidelity checks can be what refused them.
fn reserved_scopes(smoke: &mut Smoke) -> Result<()> {
    step("reserved and skeleton-confusable scopes refuse uniformly");
    claim_scope(smoke, "core", "denied")?;
    claim_scope(smoke, "sm0keorg", "denied")
}

fn permanent_claims(smoke: &mut Smoke) -> Result<()> {
    step("claims are permanent: a re-claim refuses even the owning account");
    claim_scope(smoke, "smoke", "denied")
}

fn unmatched_state(smoke: &mut Smoke) -> Result<()> {
    step("the callback refuses a state that is not its cookie's, as the cookie's flow");
    // Both flows would be granted here: the mock exchanges any code, and
    // 'statedrift' is unclaimed and fully grantable.  So nothing but the
    // state comparison can refuse, and each refusal's page shows the
    // flow came from the cookie, not from the state that arrived.
    let (login_cookie, login_state) = start(smoke, "/api/auth/login", &[])?;
    let (claim_cookie, claim_state) =
        start(smoke, "/api/auth/claim/statedrift", &user_initiated())?;
    callback_refuses(
        smoke,
        &login_cookie,
        &format!("code=smoke&state={claim_state}"),
        "/login/denied/",
    )?;
    callback_refuses(
        smoke,
        &claim_cookie,
        &format!("code=smoke&state={login_state}"),
        "/dashboard/?claim=denied",
    )?;

    step("a claim cancelled at github is refused as a claim");
    // GitHub then returns the state with `error=access_denied` and no code.
    callback_refuses(
        smoke,
        &claim_cookie,
        &format!("error=access_denied&state={claim_state}"),
        "/dashboard/?claim=denied",
    )
}

/// Requests `path`, which starts a flow, and returns what [`started`]
/// reads from the answer.
pub(crate) fn start(
    smoke: &mut Smoke,
    path: &str,
    headers: &[(String, String)],
) -> Result<(String, String)> {
    let url = smoke.url(Base::Web, path);
    smoke.http("GET", &url, headers, None)?;
    started(smoke, path)
}

/// The sealed state cookie that the last request, to `path`, set and the
/// state in its authorize redirect.
pub(crate) fn started(smoke: &Smoke, path: &str) -> Result<(String, String)> {
    flow_start(&text(&smoke.headers))
        .map_err(|missing| anyhow!("{path} {missing}: {}", capture(&smoke.headers)))
}

/// The value of the state cookie that `block` sets for the callback and
/// the state in its redirect, or the one that it lacks.
///
/// Outside Verus: this decides by searches in a `str`, such as
/// `str::contains`, which vstd does not specify.  Assumed is that they
/// find the text they are given.
/// `a_flow_starts_with_a_state_and_a_cookie_for_the_callback` covers each
/// refusal.
fn flow_start(block: &str) -> Result<(String, String), &'static str> {
    let state = state_value(&location_value(block));
    if state.is_empty() {
        return Err("answered no redirect with a state");
    }
    let cookie = state_cookie_value(block);
    // This tool sends the cookie whatever its path is; a browser does not.
    let sent = grep_lines(block, STATE_COOKIE)
        .iter()
        .any(|line| line.contains("; Path=/api/auth/callback;"));
    if cookie.is_empty() || !sent {
        return Err("set no state cookie for the callback");
    }
    Ok((cookie, state))
}

pub(crate) fn callback_refuses(
    smoke: &mut Smoke,
    cookie: &str,
    query: &str,
    expected: &str,
) -> Result<()> {
    let url = smoke.url(Base::Web, &format!("/api/auth/callback?{query}"));
    let headers = vec![("Cookie".to_owned(), format!("cabin_oauth_state={cookie}"))];
    smoke.http("GET", &url, &headers, None)?;
    let block = text(&smoke.headers).into_owned();
    let location = location_value(&block);
    if location != expected {
        bail!("/api/auth/callback?{query} answered '{location}', expected '{expected}'");
    }
    // A refusal spends the state cookie too, at the path it was set on.
    if !grep_lines(&block, STATE_COOKIE)
        .iter()
        .any(|line| line.contains("Max-Age=0") && line.contains("Path=/api/auth/callback"))
    {
        bail!(
            "the refused callback did not clear the state cookie: {}",
            capture(&smoke.headers)
        );
    }
    Ok(())
}

fn members(smoke: &mut Smoke, cookie: &str) -> Result<()> {
    invitations(smoke, cookie)?;
    answers(smoke, cookie)?;

    step("an owner removes a member");
    d1("INSERT INTO scope_members (scope_name, user_id, role) VALUES ('smoke', 3, 'member')")?;
    let remove = "/api/v1/user/scopes/smoke/members/2/remove";
    session_request(smoke, cookie, "POST", remove, 200, &csrf_headers(), None)?;
    smoke.expect_body(r#""changed":true"#)?;
    session_request(smoke, cookie, "POST", remove, 200, &csrf_headers(), None)?;
    smoke.expect_body(r#""changed":false"#)
}

fn invitations(smoke: &mut Smoke, cookie: &str) -> Result<()> {
    step("scope owners invite up to the scope's daily limit, and revoke");
    let members = "/api/v1/user/scopes/smoke/members";
    let list = "/api/v1/user/scopes/smoke/invitations";
    let invite = br#"{"github_id":2,"role":"member"}"#;
    at_daily_limit("member_invited", "smoke", || {
        let headers = csrf_headers();
        session_request(smoke, cookie, "POST", list, 429, &headers, Some(invite))?;
        smoke.expect_body("scope_rate_limited")
    })?;
    let headers = csrf_headers();
    session_request(smoke, cookie, "POST", list, 200, &headers, Some(invite))?;
    smoke.expect_body(r#""changed":true"#)?;
    smoke.expect_body(r#""expires_at":"#)?;
    session_request(smoke, cookie, "GET", list, 200, &[], None)?;
    smoke.expect_body(r#""login":"friend""#)?;
    session_request(smoke, cookie, "GET", members, 200, &[], None)?;
    smoke.expect_body(r#""role":"owner""#)?;
    if contains(&smoke.body, br#""login":"friend""#) {
        bail!(
            "an invited account is listed as a member: {}",
            capture(&smoke.body)
        );
    }

    // An open invitation keeps its role.
    let as_owner = br#"{"github_id":2,"role":"owner"}"#;
    session_request(smoke, cookie, "POST", list, 200, &headers, Some(as_owner))?;
    smoke.expect_body(r#""role":"member""#)?;
    smoke.expect_body(r#""changed":false"#)?;
    let unknown = br#"{"github_id":999,"role":"member"}"#;
    session_request(smoke, cookie, "POST", list, 400, &headers, Some(unknown))?;
    smoke.expect_body("no registry account")?;
    let json_only = vec![("Content-Type".to_owned(), "application/json".to_owned())];
    session_request(smoke, cookie, "POST", list, 403, &json_only, Some(invite))?;
    smoke.expect_body("X-CSRF-Protection")?;
    // Members are added by invitation alone.
    session_request(smoke, cookie, "POST", members, 405, &headers, Some(invite))?;

    let revoke = "/api/v1/user/scopes/smoke/invitations/2/revoke";
    session_request(smoke, cookie, "POST", revoke, 200, &headers, None)?;
    smoke.expect_body(r#""changed":true"#)?;
    session_request(smoke, cookie, "POST", revoke, 200, &headers, None)?;
    smoke.expect_body(r#""changed":false"#)?;
    let history = "/api/v1/user/scopes/smoke/history";
    session_request(smoke, cookie, "GET", history, 200, &[], None)?;
    for event in ["claimed", "invited", "revoked"] {
        smoke.expect_body(&format!(r#""event":"{event}""#))?;
    }
    Ok(())
}

/// The session's account answers invitations to `foreign`, which the
/// account `friend` owns and no allowlisted session can invite from.
fn answers(smoke: &mut Smoke, cookie: &str) -> Result<()> {
    step("an account accepts or declines its invitations");
    let invited = "INSERT INTO scope_invitations \
        VALUES ('foreign', 2, 'member', 3, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), \
                strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+1 hour'))";
    let accept = "/api/v1/user/invitations/foreign/accept";
    let decline = "/api/v1/user/invitations/foreign/decline";
    let headers = csrf_headers();
    d1(invited)?;
    let received = "/api/v1/user/invitations";
    session_request(smoke, cookie, "GET", received, 200, &[], None)?;
    smoke.expect_body(r#""scope":"foreign""#)?;
    let as_owner = br#"{"role":"owner"}"#;
    session_request(smoke, cookie, "POST", accept, 404, &headers, Some(as_owner))?;
    let as_member = br#"{"role":"member"}"#;
    session_request(
        smoke,
        cookie,
        "POST",
        accept,
        200,
        &headers,
        Some(as_member),
    )?;
    session_request(
        smoke,
        cookie,
        "POST",
        accept,
        404,
        &headers,
        Some(as_member),
    )?;
    d1("DELETE FROM scope_members WHERE scope_name = 'foreign' AND user_id = 2")?;
    d1(invited)?;
    session_request(smoke, cookie, "POST", decline, 200, &headers, None)?;
    session_request(smoke, cookie, "POST", decline, 404, &headers, None)
}

fn last_owner(smoke: &mut Smoke, cookie: &str) -> Result<()> {
    step("the last owner cannot be removed");
    let path = "/api/v1/user/scopes/smoke/members/0/remove";
    session_request(smoke, cookie, "POST", path, 409, &csrf_headers(), None)?;
    smoke.expect_body("last owner")
}

fn owner_gate(smoke: &mut Smoke, cookie: &str) -> Result<()> {
    step("the owner gate is one uniform 403 for foreign and unclaimed scopes");
    let foreign = "/api/v1/user/scopes/foreign/members";
    session_request(smoke, cookie, "GET", foreign, 403, &[], None)?;
    smoke.expect_body("not an owner")?;
    // The copy is taken before the next request overwrites the buffer,
    // and the comparison is byte identity, never parsed equality.
    let expected = smoke.body.clone();
    session_request(
        smoke,
        cookie,
        "GET",
        "/api/v1/user/scopes/ghost/members",
        403,
        &[],
        None,
    )?;
    if smoke.body != expected {
        bail!(
            "foreign-scope and unclaimed-scope owner 403s differ: {}",
            capture(&smoke.body)
        );
    }
    Ok(())
}

/// Drive the claim flow to `granted` or `denied` - initiate, capture
/// the sealed state cookie and the authorize redirect's state, then
/// complete the callback (the mock exchanges any code).  Neither hop
/// follows the redirect: the 302 *is* the subject, and the next request
/// is made by hand from what it carried.
fn claim_scope(smoke: &mut Smoke, scope: &str, expected: &str) -> Result<()> {
    let path = format!("/api/auth/claim/{scope}");
    let url = smoke.url(Base::Web, &path);
    smoke.http("GET", &url, &user_initiated(), None)?;
    let block = text(&smoke.headers);
    if !status_line_is(&block, 302) {
        bail!("{path} did not answer 302: {}", first_line(&block));
    }
    let location = location_value(&block);
    if !location.contains("/login/oauth/authorize?") {
        bail!("{path} redirect is not the authorize page: {location}");
    }
    // The dedicated roundtrip's shape: read:org, and the one registered
    // callback as the exact redirect_uri (the scope parameter follows it).
    if !location.contains("scope=read%3Aorg") {
        bail!("the claim authorize request must ask for read:org: {location}");
    }
    if !location.contains("redirect_uri=https%3A%2F%2Fcabinpkg.com%2Fapi%2Fauth%2Fcallback&") {
        bail!("the claim redirect_uri is not /api/auth/callback: {location}");
    }
    let (cookie, state) = started(smoke, &path)?;

    let url = smoke.url(
        Base::Web,
        &format!("/api/auth/callback?code=smoke&state={state}"),
    );
    let headers = vec![("Cookie".to_owned(), format!("cabin_oauth_state={cookie}"))];
    smoke.http("GET", &url, &headers, None)?;
    let block = text(&smoke.headers).into_owned();
    let location = location_value(&block);
    if location != format!("/dashboard/?claim={expected}") {
        bail!("/api/auth/callback for {scope} answered '{location}', expected claim={expected}");
    }
    // The claim-state cookie is one-shot: cleared on every outcome.
    if !grep_lines(&block, STATE_COOKIE)
        .iter()
        .any(|line| line.contains("Max-Age=0"))
    {
        bail!(
            "the claim callback did not clear the state cookie: {}",
            capture(&smoke.headers)
        );
    }
    println!("    claim {scope} -> {expected}");
    Ok(())
}

/// Fetch metadata as a browser stamps it onto one request.
fn fetch_metadata(site: &str, mode: &str, purpose: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![
        ("Sec-Fetch-Site".to_owned(), site.to_owned()),
        ("Sec-Fetch-Mode".to_owned(), mode.to_owned()),
    ];
    if let Some(purpose) = purpose {
        headers.push(("Sec-Purpose".to_owned(), purpose.to_owned()));
    }
    headers
}

/// What a browser sends on the navigation that starts a claim: the user
/// types or bookmarks the URL, since the dashboard has no form for it,
/// so the site reads `none` and not `same-origin`.  The Worker sets
/// three conditions on the headers, and each refusal case that sends
/// them breaks only one, so the case names what refused it.
fn user_initiated() -> Vec<(String, String)> {
    fetch_metadata("none", "navigate", None)
}

/// The `location` value with CRs dropped: every matching line, so a
/// duplicated header can never equal the single expected value.
pub(crate) fn location_value(block: &str) -> String {
    joined(grep_lines(block, "location: ").into_iter().map(strip_name))
}

/// The state cookie's value, up to the first `;`, from every line that
/// sets it, CRs dropped.  Empty when no line does, and for the line that
/// clears the cookie, which sets an empty value.
fn state_cookie_value(block: &str) -> String {
    joined(
        grep_lines(block, STATE_COOKIE)
            .into_iter()
            .filter_map(|line| {
                let (_, cookie) = line.split_once(": cabin_oauth_state=")?;
                cookie.split(';').next()
            }),
    )
}

/// CRs dropped from a multi-line capture: the lines join with a
/// newline first.
fn joined<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    lines.collect::<Vec<_>>().join("\n").replace('\r', "")
}

/// `sed -n 's/.*[?&]state=\([0-9a-f]*\).*/\1/p'`: the leading `.*` is
/// greedy, so the *last* `state=` parameter in a line wins, and the
/// capture is the lower-case hex run right after it.  A line with no
/// match prints nothing at all.
fn state_value(location: &str) -> String {
    location
        .split('\n')
        .filter_map(state_in_line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn state_in_line(line: &str) -> Option<&str> {
    let at = [line.rfind("?state="), line.rfind("&state=")]
        .into_iter()
        .flatten()
        .max()?;
    let rest = &line[at + "?state=".len()..];
    let end = rest
        .find(|character: char| !matches!(character, '0'..='9' | 'a'..='f'))
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: &str = concat!(
        "HTTP/1.1 302 Found\r\n",
        "location: http://127.0.0.1:8790/login/oauth/authorize\
         ?client_id=smoke&scope=read%3Aorg&state=00ff1234\r\n",
        "set-cookie: cabin_oauth_state=sealed.value; Path=/api/auth/callback; \
         HttpOnly; Secure; SameSite=Lax\r\n",
        "\r\n",
    );

    #[test]
    fn the_location_value_drops_the_name_and_the_cr() {
        let location = location_value(BLOCK);
        assert!(location.starts_with("http://127.0.0.1:8790/login/oauth/authorize?"));
        assert!(!location.contains('\r'));
        assert_eq!(location_value("HTTP/1.1 200 OK\r\n\r\n"), "");
    }

    /// A duplicated header must not collapse into one value: the
    /// comparison against the single expected string has to fail.
    #[test]
    fn duplicate_headers_join_rather_than_collapse() {
        let block = "HTTP/1.1 302 Found\r\nLocation: /a\r\nlocation: /a\r\n\r\n";
        assert_eq!(location_value(block), "/a\n/a");
    }

    #[test]
    fn the_claim_cookie_value_stops_at_the_first_attribute() {
        assert_eq!(state_cookie_value(BLOCK), "sealed.value");
        assert_eq!(state_cookie_value("HTTP/1.1 200 OK\r\n\r\n"), "");
    }

    #[test]
    fn a_flow_starts_with_a_state_and_a_cookie_for_the_callback() {
        assert_eq!(
            flow_start(BLOCK),
            Ok(("sealed.value".to_owned(), "00ff1234".to_owned()))
        );
        let no_state = "answered no redirect with a state";
        let no_cookie = "set no state cookie for the callback";
        for (text, other, missing) in [
            ("location: ", "x-location: ", no_state),
            ("&state=00ff1234", "", no_state),
            ("set-cookie: ", "x-cookie: ", no_cookie),
            ("cabin_oauth_state=", "cabin_session=", no_cookie),
            ("sealed.value", "", no_cookie),
            ("Path=/api/auth/callback;", "Path=/api/auth;", no_cookie),
            (
                "Path=/api/auth/callback;",
                "Path=/api/auth/callback/x;",
                no_cookie,
            ),
            (" Path=/api/auth/callback;", "", no_cookie),
        ] {
            let block = BLOCK.replace(text, other);
            assert_ne!(block, BLOCK, "{text}");
            assert_eq!(flow_start(&block), Err(missing), "{text} -> {other}");
        }
    }

    #[test]
    fn a_state_cookie_can_lack_attributes_and_a_value() {
        for (cookie, value) in [("bare", "bare"), ("", ""), ("; Max-Age=0", "")] {
            let block = format!("set-cookie: cabin_oauth_state={cookie}\r\n");
            assert_eq!(state_cookie_value(&block), value);
        }
    }

    #[test]
    fn the_state_is_the_last_lower_hex_parameter() {
        assert_eq!(state_value(&location_value(BLOCK)), "00ff1234");
        assert_eq!(state_value("/x?state=abc&y=1"), "abc");
        assert_eq!(state_value("/x?state=abc&state=def0"), "def0");
        // Upper-case hex is outside `[0-9a-f]`, and the run stops there.
        assert_eq!(state_value("/x?state=aBc"), "a");
        assert_eq!(state_value("/x?nostate=abc"), "");
        assert_eq!(state_value("/login/oauth/authorize?client_id=1"), "");
    }
}
