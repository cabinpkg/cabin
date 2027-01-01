use std::io::Read;
use std::time::Duration;

use cabin_core::registry::{MAX_ERROR_BODY_BYTES, OVER_BUDGET_CODE, PRIVATE_ALPHA_CODE};
use cabin_credentials::{CredentialsError, Token};

use crate::error::IndexHttpError;

/// Default per-request timeout for the sparse HTTP client.  Static
/// registries are usually fast (cached object stores or local
/// servers), so a short timeout surfaces broken links quickly.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum body size we will read for a single response.  Generous
/// enough for a per-package metadata document or a typical source
/// archive, conservative enough to refuse a runaway response.
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

const READ_RATE_LIMITED_CODE: &str = "read_rate_limited";

/// A bearer credential the client may attach to registry requests:
/// the normalized origin the token is scoped to plus the token
/// itself.  Constructed via [`RegistryAuth::for_index_url`], which
/// normalizes the origin, so a token can never be scoped to a URL
/// with a path or with userinfo.
#[derive(Clone)]
pub struct RegistryAuth {
    origin: String,
    token: Token,
    api_url: Option<String>,
}

impl RegistryAuth {
    /// Scope `token` to the origin of `index_url`.
    ///
    /// # Errors
    /// Returns [`IndexHttpError::InvalidUrl`] when `index_url` is
    /// not a valid `http(s)` URL or carries userinfo credentials.
    pub fn for_index_url(index_url: &str, token: Token) -> Result<Self, IndexHttpError> {
        let origin = cabin_credentials::normalize_origin(index_url).map_err(|err| match err {
            CredentialsError::InvalidOrigin { url, message } => {
                IndexHttpError::InvalidUrl { url, message }
            }
            other => IndexHttpError::InvalidUrl {
                url: index_url.to_owned(),
                message: other.to_string(),
            },
        })?;
        Ok(Self {
            origin,
            token,
            api_url: None,
        })
    }

    /// Hold the token to the API it was minted for, when that is known
    /// (`cabin_credentials::TokenLookup::api_url`): a `config.json` that
    /// names another one later does not get it.
    #[must_use]
    pub fn minted_for(mut self, api_url: Option<String>) -> Self {
        self.api_url = api_url;
        self
    }

    /// Whether the credential may be attached to a request for
    /// `url`: the URL's origin must equal the credential's origin
    /// exactly, and plain `http` is refused unless the host is
    /// loopback (`127.0.0.0/8`, `::1`, `localhost`) so a token is
    /// never sent in cleartext beyond local testing.
    fn applies_to(&self, url: &url::Url) -> bool {
        let same_origin = url.origin().ascii_serialization() == self.origin;
        same_origin && (url.scheme() == "https" || cabin_credentials::url_is_loopback(url.as_str()))
    }
}

impl std::fmt::Debug for RegistryAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `Token`'s own `Debug` redacts; keep the origin visible so
        // debug output still says which registry the auth targets.
        f.debug_struct("RegistryAuth")
            .field("origin", &self.origin)
            .field("token", &self.token)
            .field("api_url", &self.api_url)
            .finish()
    }
}

/// Thin blocking HTTP client used by the sparse index source.  Wraps
/// `ureq::Agent` so callers do not have to mention `ureq` directly.
#[derive(Clone)]
pub struct HttpClient {
    agent: ureq::Agent,
    max_body_bytes: usize,
    auth: Option<RegistryAuth>,
    /// The URL of the registry whose metadata or search this client
    /// reads, once [`HttpClient::for_registry`] gives it: `cabin login`
    /// takes the whole URL, and a search goes to the API's origin.
    registry: Option<String>,
}

impl HttpClient {
    /// Build a client with a 30 s timeout, body reads capped at
    /// 64 MiB, the default `ureq` TLS configuration, and redirects
    /// disabled.  Disabling redirects keeps fetches pinned to the
    /// origins the registry's own configuration names.
    pub fn new() -> Self {
        Self::with_timeout(DEFAULT_TIMEOUT)
    }

    fn with_timeout(timeout: Duration) -> Self {
        let agent = ureq::AgentBuilder::new()
            .user_agent(cabin_core::registry::USER_AGENT)
            .timeout(timeout)
            .redirects(0)
            // Each parallel index fetch keeps its connection for the next wave.
            .max_idle_connections_per_host(crate::source::PARALLEL_FETCHES)
            .build();
        Self {
            agent,
            max_body_bytes: MAX_BODY_BYTES,
            auth: None,
            registry: None,
        }
    }

    /// Name the registry at `index_url` in a refused request's error.
    pub(crate) fn for_registry(mut self, index_url: &str) -> Self {
        self.registry = Some(index_url.to_owned());
        self
    }

    /// Attach a registry credential: every request whose URL is on
    /// the credential's exact origin (and satisfies the cleartext
    /// rule, see [`RegistryAuth`]) carries `Authorization: Bearer
    /// <token>`; requests to any other origin never do.
    #[must_use]
    pub fn with_auth(mut self, auth: RegistryAuth) -> Self {
        self.auth = Some(auth);
        self
    }

    /// The API this client's credential was minted for, when known.
    pub(crate) fn minted_for(&self) -> Option<&str> {
        self.auth.as_ref()?.api_url.as_deref()
    }

    /// This client for `api`, which [`crate::HttpIndex::api_for`] gave for
    /// its credential: the one other place a token may go
    /// (`docs/remote-registry.md`, "When the token is sent").
    pub(crate) fn for_api(&self, api: &str) -> Result<Self, IndexHttpError> {
        let mut client = self.clone();
        if let Some(auth) = client.auth.take() {
            client.auth = Some(RegistryAuth::for_index_url(api, auth.token)?);
        }
        Ok(client)
    }

    /// Detach the credential, leaving a tokenless client.
    pub(crate) fn take_auth(&mut self) -> Option<RegistryAuth> {
        self.auth.take()
    }

    /// `GET` `url` and return the raw response body. `package` is
    /// embedded into errors so HTTP failures surface a useful
    /// caller-provided context.
    ///
    /// When a credential is attached ([`HttpClient::with_auth`]) and
    /// [`RegistryAuth`]'s origin / cleartext rules allow it for this
    /// URL, the request carries `Authorization: Bearer <token>`.
    ///
    /// # Errors
    /// Returns [`IndexHttpError::PackageNotFound`] on a 404, and
    /// [`IndexHttpError::ServerError`] on a 3xx (redirects are not
    /// followed) or any other non-success status.  A 401 maps to
    /// [`IndexHttpError::AuthRequired`] when the request carried no
    /// token and [`IndexHttpError::TokenRejected`] when it did; a 403
    /// maps to [`IndexHttpError::MissingScope`] only when the request
    /// carried a token (a tokenless 403 stays a
    /// [`IndexHttpError::ServerError`]); a tokenless 401 or any 403
    /// whose envelope carries the `registry_private_alpha` code maps to
    /// [`IndexHttpError::PrivateAlpha`] instead; a 503 whose envelope carries
    /// the `registry_over_budget` code maps to
    /// [`IndexHttpError::RegistryOverBudget`] (the registry's read-side
    /// budget breaker) and a 429 whose envelope carries the
    /// `read_rate_limited` code maps to
    /// [`IndexHttpError::ReadRateLimited`] (the governor's per-caller
    /// fairness refusal), both with the response's `Retry-After`
    /// seconds when usable, while any other 503 or 429 stays a
    /// [`IndexHttpError::ServerError`].  Returns
    /// [`IndexHttpError::Transport`] when reading the body fails,
    /// when the body exceeds the 64 MiB cap, or on a `ureq` transport
    /// error.
    #[tracing::instrument(name = "http_get", level = "debug", skip_all, fields(package = %package, status = tracing::field::Empty, bytes = tracing::field::Empty))]
    pub fn get_bytes(&self, url: &str, package: &str) -> Result<Vec<u8>, IndexHttpError> {
        let response = self.get(url, package)?;
        let mut body = Vec::new();
        self.capped(response)
            .read_to_end(&mut body)
            .map_err(|err| IndexHttpError::Transport {
                name: package.to_owned(),
                message: err.to_string(),
            })?;
        tracing::Span::current().record("bytes", body.len());
        Ok(body)
    }

    /// `GET` `url` and return the response's body as a stream, for a
    /// source archive: nothing is buffered.  Reading past the 64 MiB
    /// cap fails, as does a body that ends before its declared length
    /// or outlasts the request timeout; the caller's checksum is what
    /// vouches for the bytes.
    ///
    /// # Errors
    /// Mirrors [`HttpClient::get_bytes`], except that a 404 is an
    /// [`IndexHttpError::Transport`] ("artifact not found (404)").
    #[tracing::instrument(name = "http_get", level = "debug", skip_all, fields(package = %label, status = tracing::field::Empty))]
    pub fn download_stream(&self, url: &str, label: &str) -> Result<Box<dyn Read>, IndexHttpError> {
        // An archive host, which may be on another origin, refuses in its
        // own name.
        let client = Self {
            registry: None,
            ..self.clone()
        };
        let response = client.get(url, label).map_err(artifact_not_found)?;
        Ok(Box::new(self.capped(response)))
    }

    fn capped(&self, response: ureq::Response) -> Capped {
        Capped {
            body: response.into_reader(),
            limit: self.max_body_bytes,
            read: 0,
        }
    }

    /// Send the `GET` and map every non-success status.
    fn get(&self, url: &str, package: &str) -> Result<ureq::Response, IndexHttpError> {
        let auth = self
            .auth
            .as_ref()
            .filter(|auth| url::Url::parse(url).is_ok_and(|parsed| auth.applies_to(&parsed)));
        let mut request = self.agent.get(url);
        if let Some(auth) = auth {
            request = request.set("Authorization", &format!("Bearer {}", auth.token.expose()));
        }
        let result = request.call();
        let status = match &result {
            Ok(response) => Some(response.status()),
            Err(ureq::Error::Status(status, _)) => Some(*status),
            Err(ureq::Error::Transport(_)) => None,
        };
        // A label, not a quantity: the timings summary sums integers.
        if let Some(status) = status {
            tracing::Span::current().record("status", tracing::field::display(status));
        }
        match result {
            Ok(response) => {
                // `.redirects(0)` on the agent means redirects are not
                // followed, but ureq still returns the 3xx response as
                // `Ok`.  Reject it so a registry that 3xx's out to a
                // different origin surfaces as an error instead of the
                // 3xx body being returned as the document.
                let status = response.status();
                if (300..400).contains(&status) {
                    return Err(IndexHttpError::ServerError {
                        name: package.to_owned(),
                        status,
                    });
                }
                Ok(response)
            }
            Err(ureq::Error::Status(404, _)) => Err(IndexHttpError::PackageNotFound {
                name: package.to_owned(),
            }),
            // Auth statuses are mapped on whether *this request*
            // carried a token: a 401 without one means the registry
            // wants a login, a 401 despite one means the token
            // is no longer valid, and a 403 despite one suggests a
            // missing scope. An edge block can precede authentication.
            // A tokenless 403 is *not* the protocol's missing-scope
            // case (no scope was presented), so it keeps the generic
            // status mapping below.
            //
            // The `registry_private_alpha` code overrides the advice
            // for a tokenless 401 and any 403. A public read can still
            // fail if the caller presents an unadmitted credential.
            // A 401 despite a token stays that token's own failure, so
            // an admitted caller with an expired session is told to log in.
            Err(ureq::Error::Status(status @ (401 | 403), response)) => {
                // Outside Verus, which has no model of `ureq`'s response.
                // The URL only goes into the error;
                // `a_refused_download_names_the_host_that_refused` and
                // `search_sends_the_index_token_to_the_api_origin_only`
                // cover which one.
                let origin = self
                    .registry
                    .clone()
                    .unwrap_or_else(|| origin_for_error(url));
                if status == 401 && auth.is_some() {
                    return Err(IndexHttpError::TokenRejected { origin });
                }
                if envelope_code(response).as_deref() == Some(PRIVATE_ALPHA_CODE) {
                    return Err(IndexHttpError::PrivateAlpha { origin });
                }
                Err(match (status, auth.is_some()) {
                    (401, _) => IndexHttpError::AuthRequired { origin },
                    (_, true) => IndexHttpError::MissingScope { origin },
                    (status, false) => IndexHttpError::ServerError {
                        name: package.to_owned(),
                        status,
                    },
                })
            }
            // The registry's two coded read refusals, each bound to its
            // own status (`docs/remote-registry.md`, "Error envelope"):
            //
            // - `503` + `registry_over_budget` is the read-side budget
            //   breaker: reads are refused service-wide until the
            //   budget window resets.
            // - `429` + `read_rate_limited` is the governor's per-caller
            //   fairness refusal: every caller - tokened, or anonymous on
            //   a registry whose reads are public - has a daily
            //   cache-miss window.
            //
            // `503` is a status Cloudflare's own edge and runtime also
            // emit, so the envelope `code`, not the status, is what
            // identifies a refusal.  Without it either status stays the
            // generic server error, so a platform outage is not blamed
            // on the registry's budget.  `Retry-After` (delta seconds)
            // carries the reset and is read before the body consumes the
            // response; a missing or non-numeric value (an HTTP date,
            // say) degrades to no hint, mirroring the publish-side
            // mapping in `cabin-registry-api`.
            Err(ureq::Error::Status(status @ (429 | 503), response)) => {
                let retry_after_secs = response
                    .header("Retry-After")
                    .and_then(|value| value.trim().parse::<u64>().ok());
                Err(match (status, envelope_code(response).as_deref()) {
                    (429, Some(READ_RATE_LIMITED_CODE)) => {
                        IndexHttpError::ReadRateLimited { retry_after_secs }
                    }
                    (503, Some(OVER_BUDGET_CODE)) => {
                        IndexHttpError::RegistryOverBudget { retry_after_secs }
                    }
                    _ => IndexHttpError::ServerError {
                        name: package.to_owned(),
                        status,
                    },
                })
            }
            Err(ureq::Error::Status(status, _)) => Err(IndexHttpError::ServerError {
                name: package.to_owned(),
                status,
            }),
            Err(ureq::Error::Transport(transport)) => {
                // `ureq` starts its message with the URL, and the query of
                // a search holds what the user typed.  Outside Verus, which
                // has no model of `ureq`'s error;
                // `get_bytes_surfaces_transport_errors` covers it.
                let mut message = transport.to_string();
                if let Some(query) = transport.url().and_then(url::Url::query) {
                    message = message.replacen(&format!("?{query}"), "", 1);
                }
                Err(IndexHttpError::Transport {
                    name: package.to_owned(),
                    message,
                })
            }
        }
    }
}

fn artifact_not_found(err: IndexHttpError) -> IndexHttpError {
    match err {
        IndexHttpError::PackageNotFound { name } => IndexHttpError::Transport {
            name,
            message: "artifact not found (404)".to_owned(),
        },
        other => other,
    }
}

/// A response body that fails the read taking it past `limit` bytes,
/// so an oversized response is an error and never a short result.
struct Capped {
    body: Box<dyn Read + Send + Sync>,
    limit: usize,
    read: usize,
}

impl Read for Capped {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.body.read(buf)?;
        self.read += n;
        if self.read > self.limit {
            return Err(std::io::Error::other(format!(
                "response body exceeded {} bytes",
                self.limit
            )));
        }
        Ok(n)
    }
}

/// Serde shape of the registry's error envelope
/// (`docs/remote-registry.md`, "Error envelope").  Only the
/// machine-readable `code` is read here - the rendered message is the
/// client's own, and unknown fields are ignored by contract.
#[derive(serde::Deserialize)]
struct ErrorEnvelope {
    errors: Vec<ErrorEntry>,
}

#[derive(serde::Deserialize)]
struct ErrorEntry {
    #[serde(default)]
    code: Option<String>,
}

/// The first envelope entry's `code`, read from a capped body.  Missing,
/// oversized, malformed, and code-less bodies all yield `None`, so an
/// intermediary that replaced the response with its own error page can
/// never be mistaken for a coded refusal.
///
/// The cap is a rejection, not a truncation: reading one byte past it and
/// refusing what overflows is what stops an oversized body whose first
/// 64 KiB happens to parse - a coded envelope followed by padding - from
/// being accepted as the envelope it is not.
fn envelope_code(response: ureq::Response) -> Option<String> {
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_ERROR_BODY_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .ok()?;
    if body.len() > MAX_ERROR_BODY_BYTES {
        return None;
    }
    serde_json::from_slice::<ErrorEnvelope>(&body)
        .ok()?
        .errors
        .into_iter()
        .next()?
        .code
}

/// Origin string used in auth error messages: the normalized origin
/// of `url`, falling back to a userinfo-redacted spelling for the
/// (unreachable through the index paths, which reject credential
/// URLs) case where normalization refuses the URL - a raw fallback
/// could echo a `user:pw@` credential into the diagnostic.
pub(crate) fn origin_for_error(url: &str) -> String {
    cabin_credentials::normalize_origin(url).unwrap_or_else(|_| cabin_core::redact_userinfo(url))
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpClient")
            .field("max_body_bytes", &self.max_body_bytes)
            // `RegistryAuth`'s Debug redacts the token itself.
            .field("auth", &self.auth)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread::JoinHandle;

    /// Tiny HTTP server that answers `/from` with a 302 redirect to
    /// `/to`, `/to` with `200 OK` carrying a known body, `/boom` with
    /// a 500, and anything else with a 404.  Used to exercise each
    /// `get_bytes` response branch without external network access.
    struct RedirectServer {
        server: Arc<tiny_http::Server>,
        thread: Option<JoinHandle<()>>,
        url: String,
    }

    impl RedirectServer {
        fn start() -> Self {
            let server = Arc::new(
                tiny_http::Server::http("127.0.0.1:0").expect("bind tiny_http on loopback"),
            );
            let addr = server.server_addr().to_ip().expect("loopback addr");
            let url = format!("http://{addr}");
            let target = url.clone();
            let server_for_thread = Arc::clone(&server);
            let thread = std::thread::spawn(move || {
                while let Ok(req) = server_for_thread.recv() {
                    let path = req.url().to_string();
                    if path == "/from" {
                        let location = format!("{target}/to");
                        let header =
                            tiny_http::Header::from_bytes(&b"Location"[..], location.as_bytes())
                                .expect("header");
                        let _ = req.respond(tiny_http::Response::empty(302).with_header(header));
                    } else if path == "/to" {
                        let _ = req.respond(tiny_http::Response::from_string("followed"));
                    } else if path == "/boom" {
                        let _ = req.respond(tiny_http::Response::empty(500));
                    } else {
                        let _ = req.respond(tiny_http::Response::empty(404));
                    }
                }
            });
            Self {
                server,
                thread: Some(thread),
                url,
            }
        }

        fn url(&self) -> &str {
            &self.url
        }
    }

    impl Drop for RedirectServer {
        fn drop(&mut self) {
            self.server.unblock();
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    #[test]
    fn get_bytes_does_not_follow_redirects() {
        let server = RedirectServer::start();
        let client = HttpClient::new();

        let result = client.get_bytes(&format!("{}/from", server.url()), "pkg");

        match result {
            Err(IndexHttpError::ServerError { status, .. }) => {
                assert_eq!(
                    status, 302,
                    "expected 302 status surfaced as ServerError, got {status}"
                );
            }
            Ok(body) => panic!(
                "redirect should not be followed, but body was: {:?}",
                String::from_utf8_lossy(&body)
            ),
            Err(other) => panic!("expected ServerError(302), got {other:?}"),
        }
    }

    #[test]
    fn get_bytes_returns_body_on_success() {
        let server = RedirectServer::start();
        let client = HttpClient::new();

        let body = client
            .get_bytes(&format!("{}/to", server.url()), "pkg")
            .expect("2xx response with a small body succeeds");

        assert_eq!(body, b"followed");
    }

    #[test]
    fn get_bytes_maps_404_to_package_not_found() {
        let server = RedirectServer::start();
        let client = HttpClient::new();

        let result = client.get_bytes(&format!("{}/missing", server.url()), "pkg");

        match result {
            Err(IndexHttpError::PackageNotFound { name }) => assert_eq!(name, "pkg"),
            other => panic!("expected PackageNotFound, got {other:?}"),
        }
    }

    #[test]
    fn get_bytes_maps_5xx_to_server_error() {
        let server = RedirectServer::start();
        let client = HttpClient::new();

        let result = client.get_bytes(&format!("{}/boom", server.url()), "pkg");

        match result {
            Err(IndexHttpError::ServerError { name, status }) => {
                assert_eq!(name, "pkg");
                assert_eq!(status, 500);
            }
            other => panic!("expected ServerError(500), got {other:?}"),
        }
    }

    #[test]
    fn get_bytes_rejects_body_exceeding_cap() {
        let server = RedirectServer::start();
        // Shrink the cap below the 8-byte "followed" body so the
        // test does not have to stream 64 MiB through loopback.
        let client = HttpClient {
            max_body_bytes: 4,
            ..HttpClient::new()
        };

        let result = client.get_bytes(&format!("{}/to", server.url()), "pkg");

        match result {
            Err(IndexHttpError::Transport { name, message }) => {
                assert_eq!(name, "pkg");
                assert!(
                    message.contains("exceeded 4 bytes"),
                    "message should mention the cap, got: {message}"
                );
            }
            other => panic!("expected Transport error, got {other:?}"),
        }
    }

    /// A streamed body past the cap fails at the read that crosses
    /// it; a caller copying the stream never mistakes it for a
    /// complete, shorter archive.
    #[test]
    fn download_stream_fails_the_read_past_the_cap() {
        let server = RedirectServer::start();
        let client = HttpClient {
            max_body_bytes: 4,
            ..HttpClient::new()
        };

        let err = client
            .download_stream(&format!("{}/to", server.url()), "pkg")
            .unwrap()
            .read_to_end(&mut Vec::new())
            .unwrap_err();

        assert!(err.to_string().contains("exceeded 4 bytes"), "{err}");
    }

    /// The cap counts what all reads together return.
    #[test]
    fn the_cap_holds_across_small_reads() {
        let read = |body: &'static [u8]| {
            let mut capped = Capped {
                body: Box::new(body),
                limit: 4,
                read: 0,
            };
            let mut read = Vec::new();
            let mut byte = [0];
            loop {
                match capped.read(&mut byte) {
                    Ok(0) => return (read, "complete"),
                    Ok(_) => read.push(byte[0]),
                    Err(_) => return (read, "refused"),
                }
            }
        };
        assert_eq!(read(b"four"), (b"four".to_vec(), "complete"));
        assert_eq!(read(b"fives"), (b"five".to_vec(), "refused"));
    }

    #[test]
    fn a_new_client_takes_up_to_64_mib() {
        const CAP: usize = 64 * 1024 * 1024;
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let url = format!("http://{}", server.server_addr().to_ip().unwrap());
        let listener = Arc::clone(&server);
        let thread = std::thread::spawn(move || {
            while let Ok(req) = listener.recv() {
                let size = req.url()[1..].parse().unwrap();
                let body = std::io::repeat(0).take(size as u64);
                let response = tiny_http::Response::new(200.into(), vec![], body, Some(size), None);
                // The client hangs up past the cap.
                let _ = req.respond(response);
            }
        });
        let client = HttpClient::new();
        let read = |size: usize| {
            let mut body = client
                .download_stream(&format!("{url}/{size}"), "pkg")
                .unwrap();
            std::io::copy(&mut body, &mut std::io::sink())
        };
        assert_eq!(read(CAP).unwrap(), CAP as u64);
        assert!(read(CAP + 1).is_err());
        server.unblock();
        thread.join().unwrap();
    }

    #[test]
    fn a_registry_that_does_not_answer_ends_the_request() {
        // Connections wait in the backlog of a listener that accepts none.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/pkg.json", listener.local_addr().unwrap());
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let client = HttpClient::with_timeout(Duration::from_millis(50));
            sender.send(client.get_bytes(&url, "pkg"))
        });
        let answer = receiver.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(matches!(answer, Err(IndexHttpError::Transport { .. })));
    }

    /// A connection that closes before the declared length fails the
    /// stream, so a cut-off archive never reads as a complete one.
    #[test]
    fn download_stream_fails_on_a_body_shorter_than_declared() {
        use std::io::Write;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("loopback addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            // Take the request off the socket first, so closing it
            // ends the response instead of resetting the connection.
            let _ = stream.read(&mut [0u8; 4096]);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\ncut off")
                .expect("write the short response");
        });

        let result = HttpClient::new()
            .download_stream(&format!("http://{addr}/a.zip"), "pkg")
            .unwrap()
            .read_to_end(&mut Vec::new());

        server.join().expect("server thread");
        assert!(result.is_err(), "read {result:?} bytes of a cut-off body");
    }

    #[test]
    fn download_stream_reports_a_missing_archive() {
        let server = RedirectServer::start();

        let Err(err) = HttpClient::new().download_stream(&format!("{}/nope", server.url()), "pkg")
        else {
            panic!("a 404 must not open a stream");
        };

        assert!(
            err.to_string().contains("artifact not found (404)"),
            "{err}"
        );
    }

    // -----------------------------------------------------------------
    // Authenticated reads
    // -----------------------------------------------------------------

    const TEST_TOKEN: &str = "cabin_testToken12345";

    /// Tiny server for the auth tests: `/echo-auth` and `/echo-agent`
    /// answer 200 with the request's `Authorization` and `User-Agent`
    /// header value (or `none`), `/needs-auth` answers 401, and
    /// `/needs-scope` answers 403.
    struct AuthServer {
        server: Arc<tiny_http::Server>,
        thread: Option<JoinHandle<()>>,
        url: String,
    }

    impl AuthServer {
        fn start() -> Self {
            let server = Arc::new(
                tiny_http::Server::http("127.0.0.1:0").expect("bind tiny_http on loopback"),
            );
            let addr = server.server_addr().to_ip().expect("loopback addr");
            let url = format!("http://{addr}");
            let server_for_thread = Arc::clone(&server);
            let thread = std::thread::spawn(move || {
                while let Ok(req) = server_for_thread.recv() {
                    let path = req.url().to_string();
                    let echoed = match path.as_str() {
                        "/echo-auth" => Some("Authorization"),
                        "/echo-agent" => Some("User-Agent"),
                        _ => None,
                    };
                    if let Some(field) = echoed {
                        let value = req
                            .headers()
                            .iter()
                            .find(|h| h.field.equiv(field))
                            .map_or_else(|| "none".to_owned(), |h| h.value.to_string());
                        let _ = req.respond(tiny_http::Response::from_string(value));
                    } else if path == "/needs-auth" {
                        let _ = req.respond(tiny_http::Response::empty(401));
                    } else if path == "/needs-scope" {
                        let _ = req.respond(tiny_http::Response::empty(403));
                    } else {
                        let _ = req.respond(tiny_http::Response::empty(404));
                    }
                }
            });
            Self {
                server,
                thread: Some(thread),
                url,
            }
        }
    }

    impl Drop for AuthServer {
        fn drop(&mut self) {
            self.server.unblock();
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    fn auth_for(url: &str) -> RegistryAuth {
        RegistryAuth::for_index_url(url, Token::parse(TEST_TOKEN).unwrap()).unwrap()
    }

    /// The header is absent without a credential and present (with
    /// the exact `Bearer <token>` shape) when one is attached for
    /// the request origin.  Loopback `http` is the documented
    /// cleartext exception, which is what lets this test observe
    /// the header without a TLS server.
    #[test]
    fn authorization_header_present_exactly_when_credential_attached() {
        let server = AuthServer::start();
        let url = format!("{}/echo-auth", server.url);

        let body = HttpClient::new().get_bytes(&url, "pkg").unwrap();
        assert_eq!(body, b"none", "no credential must mean no header");

        let client = HttpClient::new().with_auth(auth_for(&server.url));
        let body = client.get_bytes(&url, "pkg").unwrap();
        assert_eq!(body, format!("Bearer {TEST_TOKEN}").as_bytes());
    }

    /// A registry's download statistics tell Cabin from other clients
    /// by this header.
    #[test]
    fn requests_name_cabin_and_its_version() {
        let server = AuthServer::start();
        let body = HttpClient::new()
            .get_bytes(&format!("{}/echo-agent", server.url), "pkg")
            .unwrap();
        assert_eq!(
            body,
            format!("cabin/{}", env!("CARGO_PKG_VERSION")).as_bytes()
        );
    }

    /// A credential scoped to a different origin is never attached,
    /// even though the request itself succeeds.
    #[test]
    fn authorization_header_absent_for_other_origins() {
        let server = AuthServer::start();
        let client = HttpClient::new().with_auth(auth_for("http://localhost:1/registry"));
        let body = client
            .get_bytes(&format!("{}/echo-auth", server.url), "pkg")
            .unwrap();
        assert_eq!(body, b"none");
    }

    #[test]
    fn a_credential_needs_the_url_of_a_registry() {
        for (url, shown, reason) in [
            // The reason is in the words of the URL parser.
            ("registry.example.com", "registry.example.com", ""),
            (
                "ftp://registry.example.com",
                "ftp://registry.example.com",
                "scheme",
            ),
            (
                "https://user:sesame@registry.example.com",
                "https://***@registry.example.com",
                "credentials",
            ),
        ] {
            let err =
                RegistryAuth::for_index_url(url, Token::parse(TEST_TOKEN).unwrap()).unwrap_err();
            assert!(!err.to_string().contains("sesame"), "{err}");
            let IndexHttpError::InvalidUrl { url, message } = err else {
                panic!("expected InvalidUrl, got {err:?}");
            };
            assert_eq!(url, shown);
            assert!(message.contains(reason), "{message}");
        }
    }

    /// The cleartext rule, exercised as a pure predicate: plain
    /// `http` is refused for non-loopback hosts even when the origin
    /// matches, while `https` and the loopback spellings pass.
    #[test]
    fn credential_refuses_cleartext_http_beyond_loopback() {
        for (index_url, request_url, expected) in [
            (
                "https://registry.example.com",
                "https://registry.example.com/config.json",
                true,
            ),
            (
                "http://registry.example.com",
                "http://registry.example.com/config.json",
                false,
            ),
            (
                "http://127.0.0.1:8080",
                "http://127.0.0.1:8080/config.json",
                true,
            ),
            ("http://127.5.6.7", "http://127.5.6.7/config.json", true),
            ("http://[::1]:8080", "http://[::1]:8080/config.json", true),
            (
                "http://localhost:8080",
                "http://localhost:8080/config.json",
                true,
            ),
            // Exact-origin rule: scheme, host, and port all match.
            (
                "https://registry.example.com",
                "https://registry.example.com:444/x",
                false,
            ),
            (
                "https://registry.example.com",
                "https://other.example.com/x",
                false,
            ),
            (
                "https://registry.example.com",
                "http://registry.example.com/x",
                false,
            ),
        ] {
            let auth = auth_for(index_url);
            let parsed = url::Url::parse(request_url).unwrap();
            assert_eq!(
                auth.applies_to(&parsed),
                expected,
                "auth for {index_url} against {request_url}"
            );
        }
    }

    /// 401 without a token advises `cabin login` for the origin.
    #[test]
    fn get_bytes_maps_401_without_credential_to_auth_required() {
        let server = AuthServer::start();
        let err = HttpClient::new()
            .get_bytes(&format!("{}/needs-auth", server.url), "pkg")
            .unwrap_err();
        match err {
            IndexHttpError::AuthRequired { ref origin } => {
                assert_eq!(origin, &server.url);
                let message = err.to_string();
                assert!(
                    message.contains(&format!("cabin login --index-url {}", server.url)),
                    "message must advise cabin login: {message}"
                );
                assert!(
                    !message.contains("-Z remote-registry"),
                    "authenticated reads are not experimental; the advice must not name the \
                     flag: {message}"
                );
            }
            other => panic!("expected AuthRequired, got {other:?}"),
        }
    }

    /// The archive host may be on another origin than the registry.
    #[test]
    fn a_refused_download_names_the_host_that_refused() {
        let server = AuthServer::start();
        let err = HttpClient::new()
            .for_registry("http://localhost:1/index/")
            .download_stream(&format!("{}/needs-auth", server.url), "pkg")
            .err();
        assert!(
            matches!(&err, Some(IndexHttpError::AuthRequired { origin }) if *origin == server.url),
            "{err:?}"
        );
    }

    /// `cabin login` refuses other registries, so no error advises it.
    #[test]
    fn a_registry_login_does_not_serve_gets_no_login_advice() {
        let origin = "https://registry.example.com/".to_owned();
        for err in [
            IndexHttpError::AuthRequired {
                origin: origin.clone(),
            },
            IndexHttpError::TokenRejected {
                origin: origin.clone(),
            },
            IndexHttpError::ApiChanged {
                origin,
                api: "https://new.example.com".to_owned(),
                minted_for: "https://old.example.com".to_owned(),
            },
        ] {
            let message = err.to_string();
            assert!(
                message.contains("does not serve this registry"),
                "{message}"
            );
            assert!(!message.contains("--index-url"), "{message}");
        }
    }

    /// 401 despite a token means the token is no longer valid.
    #[test]
    fn get_bytes_maps_401_with_credential_to_token_rejected() {
        let server = AuthServer::start();
        let client = HttpClient::new().with_auth(auth_for(&server.url));
        let err = client
            .get_bytes(&format!("{}/needs-auth", server.url), "pkg")
            .unwrap_err();
        match err {
            IndexHttpError::TokenRejected { ref origin } => {
                assert_eq!(origin, &server.url);
                let message = err.to_string();
                assert!(
                    message.contains("revoked or expired"),
                    "message must explain the rejection: {message}"
                );
                assert!(
                    message.contains("run `cabin login"),
                    "message must advise re-running cabin login: {message}"
                );
                assert!(
                    !message.contains(TEST_TOKEN),
                    "token bytes must never surface in errors: {message}"
                );
            }
            other => panic!("expected TokenRejected, got {other:?}"),
        }
    }

    /// An archive can be blocked before the registry checks the token.
    #[test]
    fn a_refused_authenticated_archive_keeps_scope_and_revision_guidance() {
        let server = AuthServer::start();
        let client = HttpClient::new().with_auth(auth_for(&server.url));
        let err = client
            .download_stream(&format!("{}/needs-scope", server.url), "pkg")
            .err()
            .expect("expected a refused archive");
        assert!(matches!(&err, IndexHttpError::MissingScope { origin } if *origin == server.url));
        assert!(err.to_string().contains("403"));
        assert!(err.to_string().contains("scope"));
        assert!(err.archive_advice().unwrap().contains("archive revision"));
    }

    /// Credentialed 403s use the missing-scope diagnostic.
    #[test]
    fn get_bytes_maps_403_to_missing_scope() {
        let server = AuthServer::start();
        let client = HttpClient::new().with_auth(auth_for(&server.url));
        let err = client
            .get_bytes(&format!("{}/needs-scope", server.url), "pkg")
            .unwrap_err();
        match err {
            IndexHttpError::MissingScope { ref origin } => {
                assert_eq!(origin, &server.url);
                let message = err.to_string();
                assert!(
                    message.contains("scope"),
                    "message must mention the missing scope: {message}"
                );
            }
            other => panic!("expected MissingScope, got {other:?}"),
        }
    }

    /// Server answering every request with a fixed status, body, and
    /// headers, recording whether any request carried an
    /// `Authorization` header.
    fn challenge_server(
        status: u16,
        body: impl Into<String>,
        headers: &'static [(&'static str, &'static str)],
    ) -> (Arc<tiny_http::Server>, String, JoinHandle<bool>) {
        let body = body.into();
        let server =
            Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind tiny_http on loopback"));
        let addr = server.server_addr().to_ip().expect("loopback addr");
        let url = format!("http://{addr}");
        let server_for_thread = Arc::clone(&server);
        let thread = std::thread::spawn(move || {
            let mut saw_authorization = false;
            while let Ok(req) = server_for_thread.recv() {
                saw_authorization |= req.headers().iter().any(|h| h.field.equiv("Authorization"));
                let mut response =
                    tiny_http::Response::from_string(body.clone()).with_status_code(status);
                for (name, value) in headers {
                    response.add_header(
                        tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes())
                            .expect("valid test header"),
                    );
                }
                let _ = req.respond(response);
            }
            saw_authorization
        });
        (server, url, thread)
    }

    /// The governor's per-caller fairness refusal: a coded `429`
    /// carries the daily window's reset in `Retry-After`, and on a
    /// registry whose reads are public it can reach anonymous consumers
    /// who cannot fix it by logging in - the rendering must say what
    /// resets and when.
    /// An uncoded 429 stays the generic server error.
    #[test]
    fn get_bytes_maps_a_coded_429_to_read_rate_limited() {
        const ENVELOPE: &str =
            r#"{"errors":[{"detail":"too many charged reads today","code":"read_rate_limited"}]}"#;

        let (server, url, thread) = challenge_server(429, ENVELOPE, &[("Retry-After", "3600")]);
        let err = HttpClient::new()
            .get_bytes(&format!("{url}/archives/smoke/withdep/a.zip"), "pkg")
            .unwrap_err();
        match &err {
            IndexHttpError::ReadRateLimited {
                retry_after_secs: Some(3600),
            } => {}
            other => panic!("expected ReadRateLimited, got {other:?}"),
        }
        let message = err.to_string();
        assert!(message.contains("rate limited"), "{message}");
        assert!(
            message.contains("try again in 3600 seconds"),
            "expected the Retry-After hint in: {message}"
        );
        server.unblock();
        let _ = thread.join();

        let (server, url, thread) = challenge_server(429, ENVELOPE, &[]);
        let err = HttpClient::new()
            .get_bytes(&format!("{url}/archives/smoke/withdep/a.zip"), "pkg")
            .unwrap_err();
        match &err {
            IndexHttpError::ReadRateLimited {
                retry_after_secs: None,
            } => {}
            other => panic!("expected ReadRateLimited, got {other:?}"),
        }
        assert!(err.to_string().contains("try again later"), "{err}");
        server.unblock();
        let _ = thread.join();

        let (server, url, thread) = challenge_server(
            429,
            r#"{"errors":[{"detail":"nope","code":"something_else"}]}"#,
            &[("Retry-After", "3600")],
        );
        let err = HttpClient::new()
            .get_bytes(&format!("{url}/archives/smoke/withdep/a.zip"), "pkg")
            .unwrap_err();
        match &err {
            IndexHttpError::ServerError { status: 429, .. } => {}
            other => panic!("expected the generic 429, got {other:?}"),
        }
        server.unblock();
        let _ = thread.join();
    }

    /// A 503 carrying the `registry_over_budget` code is the registry's
    /// read-side budget breaker: the message says requests are refused and
    /// carries the `Retry-After` seconds when the header is usable,
    /// degrading to "try again later" otherwise. The mapping is shared by
    /// metadata reads, search and artifact downloads (`download_stream`
    /// remaps only the 404).
    #[test]
    fn get_bytes_maps_a_coded_503_to_registry_over_budget() {
        const ENVELOPE: &str = r#"{"errors":[{"detail":"registry downloads are temporarily disabled: the registry's read budget is exhausted","code":"registry_over_budget"}]}"#;

        let (server, url, thread) = challenge_server(503, ENVELOPE, &[("Retry-After", "900")]);
        let err = HttpClient::new()
            .get_bytes(&format!("{url}/packages/smoke/withdep.json"), "pkg")
            .unwrap_err();
        match &err {
            IndexHttpError::RegistryOverBudget {
                retry_after_secs: Some(900),
            } => {}
            other => panic!("expected RegistryOverBudget, got {other:?}"),
        }
        let message = err.to_string();
        assert!(message.contains("refuses requests"), "{message}");
        assert!(message.contains("budget"), "{message}");
        assert!(
            message.contains("try again in 900 seconds"),
            "expected the Retry-After hint in: {message}"
        );
        server.unblock();
        let _ = thread.join();

        let (server, url, thread) = challenge_server(503, ENVELOPE, &[]);
        let err = HttpClient::new()
            .download_stream(&format!("{url}/archives/smoke/withdep/a.zip"), "pkg")
            .err()
            .expect("a refused download");
        match &err {
            IndexHttpError::RegistryOverBudget {
                retry_after_secs: None,
            } => {}
            other => panic!("expected RegistryOverBudget, got {other:?}"),
        }
        assert!(err.to_string().contains("try again later"), "{err}");
        server.unblock();
        let _ = thread.join();

        // A body exactly at the read cap is still an envelope; the
        // rejection starts one byte later.
        let (server, url, thread) =
            challenge_server(503, padded_envelope(MAX_ERROR_BODY_BYTES), &[]);
        let err = HttpClient::new()
            .get_bytes(&format!("{url}/packages/smoke/withdep.json"), "pkg")
            .unwrap_err();
        match &err {
            IndexHttpError::RegistryOverBudget { .. } => {}
            other => panic!("expected RegistryOverBudget, got {other:?}"),
        }
        server.unblock();
        let _ = thread.join();
    }

    /// A coded envelope padded out to `len` bytes: valid JSON on its own,
    /// which is exactly what a truncating cap would let through.
    fn padded_envelope(len: usize) -> String {
        let mut body =
            r#"{"errors":[{"detail":"over budget","code":"registry_over_budget"}]}"#.to_owned();
        body.extend(std::iter::repeat_n(' ', len - body.len()));
        body
    }

    /// The code, not the status, identifies the breaker: Cloudflare's
    /// edge and the Workers runtime emit bare 503s of their own, and a
    /// platform outage must not be reported as the registry's budget.
    /// A different code, a near-miss code, no entry, no code, an
    /// unparsable body, a body past the read cap, and the governor's
    /// code all stay the generic server error - as do the breaker's old
    /// 402, which has no mapping left, and a 429 carrying the breaker's
    /// code.
    #[test]
    fn get_bytes_keeps_uncoded_503s_and_the_old_402_generic() {
        for (status, body) in [
            (
                503,
                r#"{"errors":[{"detail":"origin is unreachable"}]}"#.to_owned(),
            ),
            (
                503,
                r#"{"errors":[{"detail":"nope","code":"something_else"}]}"#.to_owned(),
            ),
            // The comparison is exact: a code the real one is a prefix
            // of must not match.
            (
                503,
                r#"{"errors":[{"detail":"nope","code":"registry_over_budgets"}]}"#.to_owned(),
            ),
            (503, r#"{"errors":[]}"#.to_owned()),
            // The first entry is the one that counts.
            (
                503,
                r#"{"errors":[{"detail":"no"},{"detail":"no","code":"registry_over_budget"}]}"#
                    .to_owned(),
            ),
            (
                503,
                "<html><body>Service Unavailable</body></html>".to_owned(),
            ),
            // One byte past the cap.  The envelope prefix parses on its
            // own, so only a rejecting (not truncating) cap keeps this
            // generic.
            (503, padded_envelope(MAX_ERROR_BODY_BYTES + 1)),
            // Each code is bound to its own status: the other
            // refusal's code does not cross over.
            (
                503,
                r#"{"errors":[{"detail":"nope","code":"read_rate_limited"}]}"#.to_owned(),
            ),
            (
                429,
                r#"{"errors":[{"detail":"nope","code":"registry_over_budget"}]}"#.to_owned(),
            ),
            (
                402,
                r#"{"errors":[{"detail":"over budget","code":"registry_over_budget"}]}"#.to_owned(),
            ),
        ] {
            let label = format!("{status} {}", &body[..body.len().min(72)]);
            let (server, url, thread) = challenge_server(status, body, &[("Retry-After", "900")]);
            let err = HttpClient::new()
                .get_bytes(&format!("{url}/packages/smoke/withdep.json"), "pkg")
                .unwrap_err();
            match &err {
                IndexHttpError::ServerError { name, status: got } => {
                    assert_eq!(name, "pkg");
                    assert_eq!(*got, status, "case: {label}");
                }
                other => panic!("expected ServerError({status}), got {other:?}"),
            }
            assert!(!err.to_string().contains("infrastructure budget"), "{err}");
            server.unblock();
            let _ = thread.join();
        }
    }

    /// A 403 on a request that carried no token is not the
    /// protocol's missing-scope case: it keeps the generic status
    /// mapping, so unauthenticated flows against a 403-ing host are
    /// not told to debug a nonexistent stored token.
    #[test]
    fn get_bytes_maps_403_without_credential_to_server_error() {
        let server = AuthServer::start();
        let err = HttpClient::new()
            .get_bytes(&format!("{}/needs-scope", server.url), "pkg")
            .unwrap_err();
        match err {
            IndexHttpError::ServerError { name, status } => {
                assert_eq!(name, "pkg");
                assert_eq!(status, 403);
            }
            other => panic!("expected ServerError(403), got {other:?}"),
        }
    }

    /// The hosted registry's private-alpha refusal explains the service
    /// status instead of advising a login: a tokenless 401 and a 403 with
    /// or without a token map to `PrivateAlpha` on the code.  A 401
    /// despite a token stays the token's own failure (an admitted caller
    /// re-logs in), and an uncoded 401 keeps the login advice.
    #[test]
    fn get_bytes_maps_the_private_alpha_code() {
        const ENVELOPE: &str = r#"{"errors":[{"detail":"the hosted Cabin registry is in private alpha and restricted to its maintainer","code":"registry_private_alpha"}]}"#;
        let cases: [(u16, &str, bool, &str); 5] = [
            (401, ENVELOPE, false, "PrivateAlpha"),
            (403, ENVELOPE, false, "PrivateAlpha"),
            (403, ENVELOPE, true, "PrivateAlpha"),
            (401, ENVELOPE, true, "TokenRejected"),
            (
                401,
                r#"{"errors":[{"detail":"authentication required"}]}"#,
                false,
                "AuthRequired",
            ),
        ];
        for (status, body, with_token, expected) in cases {
            let (server, url, thread) = challenge_server(status, body, &[]);
            let mut client = HttpClient::new();
            if with_token {
                client = client.with_auth(auth_for(&url));
            }
            let err = client
                .get_bytes(&format!("{url}/packages/cabin-ports/zlib.json"), "pkg")
                .unwrap_err();
            let got = match &err {
                IndexHttpError::PrivateAlpha { origin } => {
                    assert_eq!(origin, &url);
                    let message = err.to_string();
                    assert!(message.contains("private alpha"), "{message}");
                    assert!(message.contains("--index-path"), "{message}");
                    assert!(!message.contains("cabin login"), "{message}");
                    "PrivateAlpha"
                }
                IndexHttpError::TokenRejected { .. } => "TokenRejected",
                IndexHttpError::AuthRequired { .. } => "AuthRequired",
                other => panic!("unexpected {other:?}"),
            };
            assert_eq!(got, expected, "status {status}, token {with_token}");
            server.unblock();
            let _ = thread.join();
        }
    }

    /// The auth-error origin fallback never echoes userinfo: a URL
    /// that fails origin normalization is redacted, not passed
    /// through raw.
    #[test]
    fn origin_for_error_redacts_userinfo_on_fallback() {
        // Userinfo URLs fail `normalize_origin`, so this exercises
        // the fallback arm.
        let rendered = origin_for_error("http://user:pw@registry.example.com/x");
        assert!(
            !rendered.contains("user:pw"),
            "credentials must be redacted: {rendered}"
        );
        // The happy path still yields the normalized origin.
        assert_eq!(
            origin_for_error("https://registry.example.com/x"),
            "https://registry.example.com"
        );
    }

    /// The redaction contract holds through the client's own Debug
    /// output too.
    #[test]
    fn client_debug_output_redacts_the_token() {
        let client = HttpClient::new().with_auth(auth_for("https://registry.example.com"));
        let rendered = format!("{client:?}");
        assert!(
            !rendered.contains("testToken"),
            "token bytes leaked through Debug: {rendered}"
        );
        assert!(
            rendered.contains("https://registry.example.com"),
            "the origin should stay visible for debugging: {rendered}"
        );
    }

    #[test]
    fn get_bytes_surfaces_transport_errors() {
        // Bind an ephemeral loopback port, then drop the listener so
        // the port is closed; connecting must fail at the transport
        // layer rather than with an HTTP status.
        let addr = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            listener.local_addr().expect("loopback addr")
        };
        let client = HttpClient::new();

        let url = format!("http://{addr}/pkg.json");
        let result = client.get_bytes(&format!("{url}?q=a+needle&limit=10"), "pkg");

        match result {
            Err(IndexHttpError::Transport { name, message }) => {
                assert_eq!(name, "pkg");
                assert!(message.starts_with(&format!("{url}: ")), "{message}");
                assert!(!message.contains("needle"), "{message}");
            }
            other => panic!("expected Transport error, got {other:?}"),
        }
    }
}
