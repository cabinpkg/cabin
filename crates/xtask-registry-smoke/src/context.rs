//! The request plumbing the whole run shares: the two dev bases, the
//! credential state, and the two response buffers.
//!
//! The two buffers are fields on one value that nearly every request
//! overwrites, and several assertions read a buffer an *earlier*
//! request wrote.  No method returns a response, because a per-request
//! response object would quietly fix the staleness the checks depend
//! on.
//!
//! The credential state is [`Smoke::auth`], a list of extra request
//! headers: empty is anonymous, one `Authorization` entry is a token,
//! and the session legs push their own `Cookie` and CSRF headers.

use std::fmt::Write as _;
use std::io::Read as _;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};

/// Which of the two `wrangler dev` instances a request goes to: the
/// registry host, or the website role (`--host cabinpkg.com`).  Each
/// instance pins the Host header the Worker's role dispatch reads, so
/// the base is what selects the role.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Base {
    Registry,
    Web,
}

/// `WEB_ORIGIN` from `wrangler.jsonc`, which the challenge, the
/// `config.json` api field and the quota details all embed.
const WEB_ORIGIN: &str = "https://cabinpkg.com";

/// The type a body is sent with when the caller names none of its own
/// (`curl --data-binary`'s default), which the routes see.
const FORM_CONTENT_TYPE: &str = "application/x-www-form-urlencoded";

/// The run's shared state: where the two dev instances are, which
/// credential the next request carries, and what the last one answered.
pub struct Smoke {
    agent: ureq::Agent,
    base: String,
    web_base: String,
    github_base: String,
    token: String,
    /// The last response body, as raw bytes - never a `String`: the
    /// byte-identity comparisons and the zip reads both run
    /// over this buffer.
    pub body: Vec<u8>,
    /// The last response's header block, in `curl -D` form.
    pub headers: Vec<u8>,
    /// Extra headers on every `check`/`request`.
    pub auth: Vec<(String, String)>,
}

impl Smoke {
    #[must_use]
    pub fn new(port: u16, web_port: u16, github_port: u16, token: String) -> Self {
        Self {
            // A redirect is the answer and never a step on the way to
            // one; the assertions are over the 3xx itself.
            //
            // The five-minute ceiling exists only to turn a wedged
            // local dev server into a loud failure naming its URL; no
            // healthy leg comes within an order of magnitude of it.
            agent: ureq::AgentBuilder::new()
                .redirects(0)
                .max_idle_connections(0)
                .timeout(std::time::Duration::from_mins(5))
                .build(),
            base: format!("http://127.0.0.1:{port}"),
            web_base: format!("http://127.0.0.1:{web_port}"),
            github_base: format!("http://127.0.0.1:{github_port}"),
            token,
            body: Vec::new(),
            headers: Vec::new(),
            auth: Vec::new(),
        }
    }

    #[must_use]
    pub fn web_origin(&self) -> &'static str {
        WEB_ORIGIN
    }

    /// The absolute URL a path resolves to on one of the two roles.
    #[must_use]
    pub fn url(&self, at: Base, path: &str) -> String {
        let base = match at {
            Base::Registry => &self.base,
            Base::Web => &self.web_base,
        };
        format!("{base}{path}")
    }

    /// The GitHub mock's address, which is neither dev role's.
    #[must_use]
    pub fn github_base(&self) -> &str {
        &self.github_base
    }

    /// The anonymous state.
    pub fn anonymous(&mut self) {
        self.auth.clear();
    }

    /// The ordinary publish/yank token.
    pub fn as_publisher(&mut self) {
        self.auth = bearer(&self.token);
    }

    /// The verify-scoped token, which the seeding block derives from the
    /// publisher's by suffix.  Admin listings and the governor only;
    /// verdict `PATCH`es authenticate with an OIDC JWT instead
    /// ([`Smoke::verdict_patch`]).
    pub fn as_verifier(&mut self) {
        self.auth = bearer(&format!("{}-verify", self.token));
    }

    /// The seeded trustpub publish-arm token, the confined no-verify
    /// shape a CI workflow holds.  The negative subject for the
    /// verify-scope gates: the seeded publisher session carries `verify`,
    /// so this is the credential that must be refused on the admin plane
    /// and see pending versions as missing.
    pub fn as_ci_publisher(&mut self) {
        self.auth = bearer(&format!("{}-noverify", self.token));
    }

    /// A live session token held by an account `ALLOWED_GITHUB_IDS`
    /// does not admit: the private alpha's negative subject.
    pub fn as_outsider(&mut self) {
        self.auth = bearer(&format!("{}-outsider", self.token));
    }

    /// A fresh verifier OIDC JWT from the GitHub mock's local-only mint
    /// endpoint, claims overridden by the `overrides` JSON object
    /// (`{}` mints the pinned defaults).  Fresh per call on purpose:
    /// the verdict endpoint consumes each JWT's jti once, so a token
    /// can never be presented twice.
    ///
    /// # Errors
    ///
    /// If the mock refuses to mint or answers an unexpected shape.
    pub fn mint_verifier_jwt(&mut self, overrides: &str) -> Result<String> {
        let url = format!("{}/__oidc/token", self.github_base);
        let status = self.http("POST", &url, &[], Some(overrides.as_bytes()))?;
        if status != 200 {
            bail!("the GitHub mock refused to mint a verifier JWT: {status}");
        }
        let minted: serde_json::Value =
            serde_json::from_slice(&self.body).context("parse the minted JWT envelope")?;
        minted
            .get("jwt")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .with_context(|| format!("no jwt in the mint answer: {minted}"))
    }

    /// The GitHub mock's Actions-shaped mint, as
    /// `ACTIONS_ID_TOKEN_REQUEST_URL` carries it: query string included,
    /// so the caller appends `&audience=`.
    #[must_use]
    pub fn actions_mint_url(&self) -> String {
        format!("{}/__actions/token?api-version=2.0", self.github_base)
    }

    /// The GitHub mock's count of `/.well-known/jwks` fetches
    /// (`/__jwks/hits`) - the upstream-cost observable the admission
    /// leg bounds.
    ///
    /// # Errors
    ///
    /// If the mock cannot answer or answers an unexpected shape.
    pub fn jwks_hits(&mut self) -> Result<u64> {
        let url = format!("{}/__jwks/hits", self.github_base);
        let status = self.http("GET", &url, &[], None)?;
        if status != 200 {
            bail!("the GitHub mock refused the jwks hit count: {status}");
        }
        let counted: serde_json::Value =
            serde_json::from_slice(&self.body).context("parse the jwks hit count")?;
        counted
            .get("hits")
            .and_then(serde_json::Value::as_u64)
            .with_context(|| format!("no hits in the count answer: {counted}"))
    }

    /// The URLs the mock's Cloudflare purge API has accepted
    /// (`/__purge/urls`).
    ///
    /// # Errors
    ///
    /// If the mock cannot answer or answers an unexpected shape.
    pub fn purged_urls(&mut self) -> Result<Vec<String>> {
        let url = format!("{}/__purge/urls", self.github_base);
        let status = self.http("GET", &url, &[], None)?;
        if status != 200 {
            bail!("the GitHub mock refused the purged URLs: {status}");
        }
        let answer: serde_json::Value =
            serde_json::from_slice(&self.body).context("parse the purged URLs")?;
        serde_json::from_value(answer["urls"].clone())
            .with_context(|| format!("no urls in the purge answer: {answer}"))
    }

    /// The workflow dispatches the mock has accepted and refused
    /// (`/__app/dispatches`).
    ///
    /// # Errors
    ///
    /// If the mock cannot answer or answers an unexpected shape.
    pub fn dispatches(&mut self) -> Result<(u64, u64)> {
        let url = format!("{}/__app/dispatches", self.github_base);
        let status = self.http("GET", &url, &[], None)?;
        if status != 200 {
            bail!("the GitHub mock refused the dispatch counts: {status}");
        }
        let counted: serde_json::Value =
            serde_json::from_slice(&self.body).context("parse the dispatch counts")?;
        counted["accepted"]
            .as_u64()
            .zip(counted["refused"].as_u64())
            .with_context(|| format!("no counts in the dispatch answer: {counted}"))
    }

    /// Makes the mock's dispatch endpoint refuse (`refuse`) or accept
    /// (`accept`) from here on.
    ///
    /// # Errors
    ///
    /// If the mock does not take the change.
    pub fn answer_dispatches(&mut self, state: &str) -> Result<()> {
        self.mock_post(&format!("/__app/{state}"))
    }

    /// Makes the mock's purge API report failure (`fail`) or accept
    /// again (`ok`).
    ///
    /// # Errors
    ///
    /// If the mock refuses the switch.
    pub fn purges(&mut self, state: &str) -> Result<()> {
        self.mock_post(&format!("/__purge/{state}"))
    }

    /// Sets one of the GitHub mock's toggles.
    ///
    /// # Errors
    ///
    /// If the mock does not know the toggle.
    pub fn mock_post(&mut self, path: &str) -> Result<()> {
        let url = format!("{}{path}", self.github_base);
        let status = self.http("POST", &url, &[], None)?;
        if status != 200 {
            bail!("POST {url} returned {status}");
        }
        Ok(())
    }

    /// A text field of the last body, an answer that holds a new token.
    ///
    /// # Errors
    ///
    /// If the answer has no such field.
    pub fn minted(&self, field: &str) -> Result<String> {
        let answer: serde_json::Value =
            serde_json::from_slice(&self.body).context("parse the token answer")?;
        answer[field]
            .as_str()
            .map(str::to_owned)
            .with_context(|| format!("no {field} in the token answer: {answer}"))
    }

    /// The bytes a registry path answers.  [`Smoke::body`] and
    /// [`Smoke::headers`] keep what the previous request left in them.
    ///
    /// # Errors
    ///
    /// If the request cannot be sent.
    pub fn download(&mut self, path: &str) -> Result<Vec<u8>> {
        let url = self.url(Base::Registry, path);
        let auth = self.auth.clone();
        let body = std::mem::take(&mut self.body);
        let headers = std::mem::take(&mut self.headers);
        let outcome = self.http("GET", &url, &auth, None);
        self.headers = headers;
        let answer = std::mem::replace(&mut self.body, body);
        outcome.map(|_| answer)
    }

    /// A verdict PATCH as the verify workflow delivers it: a freshly
    /// minted OIDC JWT as the bearer.  Deliberately not through
    /// [`Smoke::auth`], which keeps whatever credential the surrounding
    /// leg holds.
    ///
    /// # Errors
    ///
    /// As [`Smoke::request_at`].
    pub fn verdict_patch(&mut self, path: &str, data: &[u8], expected: &[u16]) -> Result<()> {
        let jwt = self.mint_verifier_jwt("{}")?;
        let url = self.url(Base::Web, path);
        let status = self.http("PATCH", &url, &bearer(&jwt), Some(data))?;
        self.expect_status(&format!("PATCH {path}"), status, expected)
    }

    /// One request, writing [`Smoke::body`] and [`Smoke::headers`] -
    /// the primitive the checks below are built on, and the escape
    /// hatch for the legs that need their own method, headers or range.
    ///
    /// `headers` are the only extra headers sent: an empty list sends
    /// none, not an empty-valued header.
    ///
    /// # Errors
    ///
    /// If the request cannot be made at all, or its body cannot be
    /// read.  A non-2xx status is an answer, not an error: it is
    /// returned as the status.
    pub fn http(
        &mut self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&[u8]>,
    ) -> Result<u16> {
        // The shell smoke's requests each paid a forked curl's startup
        // (~30 ms), and in-process HTTP without a pause wedged workerd
        // nondeterministically (an admin-plane GET right after the
        // early-answered oversized PATCH hung on a fresh connection), so
        // the pacing is part of the environment the run was written for,
        // not an optimization to strip.
        std::thread::sleep(std::time::Duration::from_millis(25));
        let mut request = self.agent.request(method, url);
        for (name, value) in headers {
            request = request.set(name, value);
        }
        let sent = match body {
            Some(data) => {
                if !headers
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                {
                    request = request.set("Content-Type", FORM_CONTENT_TYPE);
                }
                request.send_bytes(data)
            }
            None => request.call(),
        };
        let response = match sent {
            // A refusal is the assertion's subject everywhere in this
            // run, so a non-2xx status is unwrapped rather than raised.
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(error) => return Err(error).with_context(|| format!("{method} {url} failed")),
        };

        let status = response.status();
        self.headers = header_block(&response);
        self.body = Vec::new();
        response
            .into_reader()
            .read_to_end(&mut self.body)
            .with_context(|| format!("reading the body of {method} {url}"))?;
        Ok(status)
    }

    /// A GET with the current credential whose status must be one of
    /// `expected`; the body lands in [`Smoke::body`].
    ///
    /// # Errors
    ///
    /// If the status is none of `expected`.
    pub fn check_at(&mut self, at: Base, path: &str, expected: &[u16]) -> Result<()> {
        let url = self.url(at, path);
        let auth = self.auth.clone();
        let status = self.http("GET", &url, &auth, None)?;
        self.expect_status(path, status, expected)
    }

    /// `check_at` on the registry host.
    ///
    /// # Errors
    ///
    /// As [`Smoke::check_at`].
    pub fn check(&mut self, path: &str, expected: &[u16]) -> Result<()> {
        self.check_at(Base::Registry, path, expected)
    }

    /// `check_at` on the website origin.
    ///
    /// # Errors
    ///
    /// As [`Smoke::check_at`].
    pub fn wcheck(&mut self, path: &str, expected: &[u16]) -> Result<()> {
        self.check_at(Base::Web, path, expected)
    }

    /// Sends `data` as a `method` request with the current credential;
    /// the response body lands in [`Smoke::body`].
    ///
    /// # Errors
    ///
    /// If the status is none of `expected`.
    pub fn request_at(
        &mut self,
        at: Base,
        method: &str,
        path: &str,
        data: &[u8],
        expected: &[u16],
    ) -> Result<()> {
        let url = self.url(at, path);
        let auth = self.auth.clone();
        let status = self.http(method, &url, &auth, Some(data))?;
        self.expect_status(&format!("{method} {path}"), status, expected)
    }

    /// `request_at` on the website origin, the only role serving the
    /// mutation routes.
    ///
    /// # Errors
    ///
    /// As [`Smoke::request_at`].
    pub fn wrequest(
        &mut self,
        method: &str,
        path: &str,
        data: &[u8],
        expected: &[u16],
    ) -> Result<()> {
        self.request_at(Base::Web, method, path, data, expected)
    }

    /// A publish as a new upload operation: a fresh `Cabin-Upload-Id`,
    /// returned for the legs that read the stored object or send the
    /// operation again.  A publish that must carry no id at all goes
    /// through [`Smoke::wrequest`].
    ///
    /// # Errors
    ///
    /// As [`Smoke::request_at`].
    pub fn publish(&mut self, path: &str, data: &[u8], expected: &[u16]) -> Result<String> {
        // The clock is the id: requests are sequential and paced, and a
        // rerun over the same local state must not repeat an earlier
        // run's ids.
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let upload_id = format!("{nanos:032x}");
        self.publish_as(&upload_id, path, data, expected)?;
        Ok(upload_id)
    }

    /// A publish under a given `Cabin-Upload-Id`: that operation sent
    /// again, or an id the registry must refuse.
    ///
    /// # Errors
    ///
    /// As [`Smoke::request_at`].
    pub fn publish_as(
        &mut self,
        upload_id: &str,
        path: &str,
        data: &[u8],
        expected: &[u16],
    ) -> Result<()> {
        let url = self.url(Base::Web, path);
        let mut headers = self.auth.clone();
        headers.push(("Cabin-Upload-Id".to_owned(), upload_id.to_owned()));
        let status = self.http("PUT", &url, &headers, Some(data))?;
        self.expect_status(&format!("PUT {path}"), status, expected)
    }

    /// The last body must contain `fixed`.  `grep -qF`, so a fixed
    /// string and never a pattern.
    ///
    /// # Errors
    ///
    /// If the body does not contain it.
    pub fn expect_body(&self, fixed: &str) -> Result<()> {
        let needle = fixed.as_bytes();
        // No leg passes an empty needle, and `windows(0)` would panic.
        let found = needle.is_empty()
            || self
                .body
                .windows(needle.len())
                .any(|window| window == needle);
        if found {
            return Ok(());
        }
        bail!(
            "response body missing {fixed}: {}",
            String::from_utf8_lossy(&self.body)
        )
    }

    fn expect_status(&self, subject: &str, status: u16, expected: &[u16]) -> Result<()> {
        if expected.contains(&status) {
            println!("{}", ok_line(subject, status));
            return Ok(());
        }
        bail!(mismatch(subject, status, expected, &self.body))
    }
}

pub(crate) fn bearer(token: &str) -> Vec<(String, String)> {
    vec![("Authorization".to_owned(), format!("Bearer {token}"))]
}

/// Four leading spaces, and `<method> <path>` or a bare path as the
/// subject.
fn ok_line(subject: &str, status: u16) -> String {
    format!("    {subject} -> {status}")
}

/// The failure wording for an unexpected status.
fn mismatch(subject: &str, status: u16, expected: &[u16], body: &[u8]) -> String {
    format!(
        "{subject} returned {status}, expected one of: {} (body: {})",
        statuses(expected),
        String::from_utf8_lossy(body)
    )
}

/// The expected statuses, space separated.
fn statuses(expected: &[u16]) -> String {
    expected
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The header block in `curl -D` form: the status line, then every
/// header line, CRLF throughout, terminated by a blank line.  The
/// assertions over it are line-wise, anchored and duplicate-sensitive
/// (`grep -i '^www-authenticate:'` must see a second copy), so it stays
/// raw text rather than a map.
///
/// Two limits, neither observable here: `ureq` reports header names
/// lowercased and does not expose the wire ORDER across different
/// names, so lines are grouped by name in first-appearance order with
/// each name's duplicates in order; and a header whose value is not
/// UTF-8 is dropped.  Every assertion in the run is `grep -i` over
/// ASCII headers.
fn header_block(response: &ureq::Response) -> Vec<u8> {
    let mut block = format!(
        "{} {} {}\r\n",
        response.http_version(),
        response.status(),
        response.status_text()
    );
    let mut written: Vec<String> = Vec::new();
    for name in response.headers_names() {
        if written.contains(&name) {
            continue;
        }
        for value in response.all(&name) {
            let _ = write!(block, "{name}: {value}\r\n");
        }
        written.push(name);
    }
    block.push_str("\r\n");
    block.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::io::{BufRead as _, BufReader};
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// A loopback server answering `responses` in order and handing
    /// back each request's head.  The repository pulls in no HTTP mock
    /// crate, and the header block and the sent headers are only
    /// observable through a real response.
    fn serve(responses: Vec<&'static str>) -> (u16, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut head = String::new();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    if let Some(value) = line
                        .to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|value| value.trim().parse::<usize>().ok())
                    {
                        length = value;
                    }
                    head.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0u8; length];
                let _ = reader.read_exact(&mut body);
                let _ = sender.send(head);
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (port, receiver)
    }

    fn smoke(port: u16) -> Smoke {
        Smoke::new(port, port, port, "cabin_smoke".to_owned())
    }

    #[test]
    fn the_header_block_keeps_duplicates_and_the_status_line() {
        let (port, _requests) = serve(vec![concat!(
            "HTTP/1.1 401 Unauthorized\r\n",
            "WWW-Authenticate: Cabin login_url=\"https://cabinpkg.com/docs/remote-registry\"\r\n",
            "Set-Cookie: a=1\r\n",
            "Set-Cookie: b=2\r\n",
            "Content-Length: 5\r\n",
            "Connection: close\r\n",
            "\r\n",
            "hello",
        )]);
        let mut smoke = smoke(port);
        let status = smoke
            .http("GET", &smoke.url(Base::Registry, "/config.json"), &[], None)
            .expect("request");

        assert_eq!(status, 401);
        assert_eq!(smoke.body, b"hello");
        let headers = String::from_utf8(smoke.headers).expect("utf8");
        assert!(
            headers.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
            "{headers}"
        );
        assert!(
            headers.contains("set-cookie: a=1\r\nset-cookie: b=2\r\n"),
            "a map would have dropped one: {headers}"
        );
        assert!(headers.ends_with("\r\n\r\n"), "{headers}");
    }

    #[test]
    fn an_empty_header_list_sends_no_extra_headers() {
        let (port, requests) = serve(vec!["HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"]);
        let mut smoke = smoke(port);
        smoke
            .http("GET", &smoke.url(Base::Registry, "/healthz"), &[], None)
            .expect("request");

        let head = requests.recv().expect("head");
        assert!(
            !head.to_ascii_lowercase().contains("authorization"),
            "{head}"
        );
        assert!(
            !head.to_ascii_lowercase().contains("content-type"),
            "{head}"
        );
    }

    #[test]
    fn a_body_defaults_to_the_urlencoded_type_unless_named() {
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        let (port, requests) = serve(vec![ok, ok]);
        let mut smoke = smoke(port);
        let url = smoke.url(Base::Web, "/api/v1/packages");
        smoke
            .http("POST", &url, &[], Some(b"payload"))
            .expect("post");
        let named = vec![("Content-Type".to_owned(), "application/json".to_owned())];
        smoke
            .http("POST", &url, &named, Some(b"{}"))
            .expect("post json");

        let default = requests.recv().expect("head").to_ascii_lowercase();
        assert!(
            default.contains("content-type: application/x-www-form-urlencoded"),
            "{default}"
        );
        let overridden = requests.recv().expect("head").to_ascii_lowercase();
        assert!(
            overridden.contains("content-type: application/json"),
            "{overridden}"
        );
        assert!(
            !overridden.contains("x-www-form-urlencoded"),
            "{overridden}"
        );
    }

    #[test]
    fn the_credential_state_rides_every_check() {
        let refused = concat!(
            "HTTP/1.1 401 Unauthorized\r\n",
            "Content-Length: 5\r\n",
            "Connection: close\r\n",
            "\r\n",
            "nope!",
        );
        let (port, requests) = serve(vec![refused, refused]);
        let mut smoke = smoke(port);
        smoke.as_publisher();
        smoke.check("/config.json", &[401]).expect("expected 401");
        assert!(
            requests
                .recv()
                .expect("head")
                .contains("Authorization: Bearer cabin_smoke")
        );

        let failure = smoke
            .check("/config.json", &[200, 404])
            .expect_err("a 401 is not one of the expected statuses");
        assert_eq!(
            failure.to_string(),
            "/config.json returned 401, expected one of: 200 404 (body: nope!)"
        );
        let _ = requests.recv();
    }

    /// The registry takes exactly 32 lower-case hex digits
    /// (`api/src/upload.rs`, `parse_id`), and a new operation must
    /// not reuse an earlier one's.
    #[test]
    fn a_publish_carries_a_fresh_well_formed_upload_id() {
        let created = "HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n";
        let (port, requests) = serve(vec![created, created]);
        let mut smoke = smoke(port);
        let path = "/api/v1/packages/smoke/withdep/0.2.0";
        let first = smoke.publish(path, b"body", &[201]).expect("publish");
        let second = smoke.publish(path, b"body", &[201]).expect("publish");

        assert_eq!(first.len(), 32, "{first}");
        assert!(
            first
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
            "{first}"
        );
        assert_ne!(first, second);
        assert!(
            requests
                .recv()
                .expect("head")
                .contains(&format!("Cabin-Upload-Id: {first}\r\n"))
        );
    }

    #[test]
    fn expect_body_is_a_fixed_substring_over_the_shared_buffer() {
        let mut smoke = smoke(0);
        smoke.body = br#"{"github_id":0,"login":"smoke"}"#.to_vec();
        smoke.expect_body(r#""github_id":0"#).expect("present");
        assert_eq!(
            smoke
                .expect_body(r#""login":"ghost""#)
                .expect_err("absent")
                .to_string(),
            r#"response body missing "login":"ghost": {"github_id":0,"login":"smoke"}"#
        );
    }
}
