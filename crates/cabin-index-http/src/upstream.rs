//! The one download of a `[package.upstream]` archive.
//!
//! The URL is publisher-controlled and so is every redirect it answers
//! with; what vouches for the bytes is the declared SHA-256 the caller
//! checks afterwards, never the transport.  The request therefore runs
//! on an agent of its own, apart from the registry client, so nothing
//! of the user's - no credential, no cookie - can ride on it.
//!
//! `ureq` follows the redirects, holding every hop to `https`
//! (`https_only`) and reading a relative `Location` against the URL
//! that answered with it.
//!
//! Two clocks bound a request.  Every read and write gets
//! `STALL_TIMEOUT`: a transfer that stops moving fails that long
//! after its last byte, so a stall costs one retry rather than the
//! whole deadline, while a slow transfer that keeps moving is let run.
//! `ureq` cannot also hold the request to the deadline, as its deadline
//! replaces the read timeout with the time left, so the deadline is
//! kept here: the exchange up to the response headers, DNS included,
//! and then the reads of the body each run on a thread the deadline
//! abandons.  A read of the body needs its own: it may take many socket
//! reads, of chunk framing or of TLS records that carry no body, each
//! inside the stall timeout.  The deadline ends the wait, not the
//! thread: one abandoned keeps its connection, never `dest`, until the
//! host stops sending or the process exits, as `ureq` offers no way to
//! cancel it.
//!
//! A failure that may pass ([`UpstreamFetchError::is_transient`]) is
//! retried, [`ATTEMPTS`] requests in all.  The pause before a retry
//! starts at two seconds and doubles, each drawn at random from half to
//! one and a half times that, so clients that failed together do not
//! return together; a host's `Retry-After` lengthens it, up to a
//! minute, and a longer one ends the download at once.  The deadline is
//! the whole download's: no pause or retry runs past it.
//!
//! Mirrors the user configured are asked first ([`fetch_mirrored`]),
//! each once, in order, by the archive's SHA-256, under the same rules.
//! They share half the time left, each getting an equal part of what
//! remains of that half when its turn comes, so a slow mirror leaves the
//! later ones their time and upstream the other half.  Their bytes are
//! believed only when they hash to the pin.
//!
//! A diagnostic names a URL a redirect led to without its credentials,
//! query or fragment, where a signed URL keeps its signature, and a
//! malformed one not at all.  (A transport failure names only the URL requested:
//! `ureq` gives it that one.)
//!
//! Destination addresses are not filtered.  A host on an internal
//! network is reached only over `https` with a certificate the
//! compiled-in roots accept, by a `GET` that carries nothing of the
//! user's and whose body is discarded unless it hashes to the pin.

use std::fmt;
use std::fs::File;
use std::io::{Read, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cabin_core::escape_control_chars;
use thiserror::Error;

/// The size cap, part of the documented provenance contract
/// (`docs/manifest.md`): a larger archive cannot be verified, so it
/// cannot be a published port's.
pub const MAX_BYTES: u64 = 256 * 1024 * 1024;

/// How long a client gives one archive, its retries included.  The
/// registry verifier passes what is left of its own budget instead.
pub const TRANSFER_CAP: Duration = Duration::from_mins(10);

/// How many requests [`fetch`] makes for one archive, the first
/// included.
pub const ATTEMPTS: u32 = 3;

/// The pause before the first retry, doubled before each later one.
const BACKOFF: Duration = Duration::from_secs(2);

/// The longest `Retry-After` a retry waits out.
const MAX_RETRY_AFTER: Duration = Duration::from_mins(1);

/// `ureq` gives each address a host resolves to half of what is left of
/// it, so a host whose first address does not answer still gets several
/// seconds on the next.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a transfer may go without a byte arriving.  A loaded
/// upstream host can take half a minute to start its answer
/// (download.osgeo.org took 27 s on 2026-12-10), so a minute.
const STALL_TIMEOUT: Duration = Duration::from_mins(1);

const MAX_REDIRECTS: u32 = 10;

/// Why an upstream archive did not arrive.  The variants separate what
/// a user can act on: a wrong or unsafe URL, an archive upstream
/// removed, a host that says to come back later, and a network that
/// did not answer.
#[derive(Debug, Error)]
pub enum UpstreamFetchError {
    #[error(
        "{} is not an https url, or redirects to one that is not",
        escape_control_chars(url)
    )]
    NotHttps { url: String },

    #[error(
        "{} redirected more than {MAX_REDIRECTS} times",
        escape_control_chars(url)
    )]
    TooManyRedirects { url: String },

    #[error(
        "{} was not found (HTTP {status}); upstream may have removed or moved it",
        escape_control_chars(url)
    )]
    NotFound { url: String, status: u16 },

    #[error(
        "{} is rate limited or unavailable (HTTP {status}); try again later",
        escape_control_chars(url)
    )]
    Unavailable { url: String, status: u16 },

    #[error("{} answered HTTP {status}", escape_control_chars(url))]
    Status { url: String, status: u16 },

    /// The connection or the transfer failed.  `message` starts with
    /// the URL.
    #[error("could not fetch {}", escape_control_chars(message))]
    Transport { message: String },

    /// A URL no request can be made to, such as a malformed redirect.
    /// `message` starts with the URL.
    #[error("could not request {}", escape_control_chars(message))]
    BadUrl { message: String },

    #[error("{} is larger than {MAX_BYTES} bytes", escape_control_chars(url))]
    TooLarge { url: String },

    #[error("{} did not arrive in time", escape_control_chars(url))]
    TimedOut { url: String },

    #[error("failed to write {}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl UpstreamFetchError {
    /// Whether the failure may pass: the network or the host failed,
    /// not the request, so the same request may succeed later.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Unavailable { .. } | Self::Transport { .. } | Self::TimedOut { .. }
        )
    }
}

/// `GET` the archive at `url` into the file `dest`, which is created or
/// truncated, finishing before `deadline`.  A failure that may pass is
/// retried as the module describes, and `on_retry` hears of each retry
/// before its pause.  A failure may leave a partial `dest`, so callers
/// download beside the place they keep the archive and move it there
/// once its checksum holds.
///
/// # Errors
/// The last request's [`UpstreamFetchError`].
pub fn fetch(
    url: &str,
    dest: &Path,
    deadline: Instant,
    on_retry: &mut dyn FnMut(fmt::Arguments<'_>),
) -> Result<(), UpstreamFetchError> {
    fetch_with(url, dest, deadline, true, BACKOFF, STALL_TIMEOUT, on_retry)
}

/// [`fetch`], after asking each of `mirrors`, `https` URL templates
/// whose `{sha256}` stands for `sha256`, the archive's lowercase hex
/// SHA-256, for the archive, in order and once each.  A mirror's answer
/// is kept only when it hashes to `sha256`; a mirror that does not hold
/// the archive (`404` or `410`) is passed over, and one that fails or
/// serves other bytes with a warning through `warn`, which also hears of
/// each retry of `url`.
///
/// # Errors
/// [`fetch`]'s, or a failure to write or read `dest`.
pub fn fetch_mirrored(
    mirrors: &[String],
    sha256: &str,
    url: &str,
    dest: &Path,
    deadline: Instant,
    warn: &mut dyn FnMut(fmt::Arguments<'_>),
) -> Result<(), UpstreamFetchError> {
    fetch_from_sources(
        mirrors,
        sha256,
        deadline,
        warn,
        Instant::now,
        mirror_request(dest, true),
        |until, warn| fetch(url, dest, until, warn),
    )
}

/// A mirror gets one attempt, bounded by its own cutoff. Keep the
/// upstream deadline out of this adapter and hash the file it wrote.
fn mirror_request(
    dest: &Path,
    https_only: bool,
) -> impl Fn(&str, Instant) -> Result<String, UpstreamFetchError> {
    move |mirror, cutoff| {
        request(mirror, dest, cutoff, https_only, STALL_TIMEOUT).map_err(|(error, _)| error)?;
        File::open(dest)
            .and_then(cabin_core::hash::hash_reader)
            .map_err(|source| UpstreamFetchError::Io {
                path: dest.to_path_buf(),
                source,
            })
    }
}

/// Share the caller's deadline across mirrors and upstream. The clock
/// and the transfers are effects. Tests can spend a mirror's whole
/// allowance without depending on when a socket thread runs.
fn fetch_from_sources(
    mirrors: &[String],
    sha256: &str,
    deadline: Instant,
    warn: &mut dyn FnMut(fmt::Arguments<'_>),
    mut clock: impl FnMut() -> Instant,
    mut download: impl FnMut(&str, Instant) -> Result<String, UpstreamFetchError>,
    upstream: impl FnOnce(Instant, &mut dyn FnMut(fmt::Arguments<'_>)) -> Result<(), UpstreamFetchError>,
) -> Result<(), UpstreamFetchError> {
    let now = clock();
    let share = now + deadline.saturating_duration_since(now) / 2;
    for (asked, template) in (0_u32..).zip(mirrors) {
        let mirror = template.replace("{sha256}", sha256);
        let now = clock();
        let unasked = u32::try_from(mirrors.len()).unwrap_or(u32::MAX) - asked;
        let cutoff = now + share.saturating_duration_since(now) / unasked;
        // Each reason leaves out the URL that failed: a redirect's may be
        // a signed one.
        let why = match download(&mirror, cutoff) {
            Ok(actual) => {
                if actual == sha256 {
                    return Ok(());
                }
                format!("served bytes that do not hash to the pin but to sha256:{actual}")
            }
            Err(UpstreamFetchError::NotFound { .. }) => continue,
            Err(error @ UpstreamFetchError::Io { .. }) => return Err(error),
            Err(
                UpstreamFetchError::Unavailable { status, .. }
                | UpstreamFetchError::Status { status, .. },
            ) => format!("answered HTTP {status}"),
            Err(UpstreamFetchError::TimedOut { .. }) => "did not answer in time".to_owned(),
            Err(UpstreamFetchError::TooLarge { .. }) => {
                format!("served more than {MAX_BYTES} bytes")
            }
            Err(UpstreamFetchError::Transport { .. }) => "could not be reached".to_owned(),
            Err(_) => "failed".to_owned(),
        };
        warn(format_args!(
            "upstream mirror {} {why}; trying the next source",
            escape_control_chars(&mirror)
        ));
    }
    upstream(deadline, warn)
}

/// [`fetch`] with the scheme rule, the backoff and the stall timeout
/// switchable, so tests can reach a loopback `http` server through the
/// same code without waiting.
fn fetch_with(
    url: &str,
    dest: &Path,
    deadline: Instant,
    https_only: bool,
    backoff: Duration,
    stall: Duration,
    on_retry: &mut dyn FnMut(fmt::Arguments<'_>),
) -> Result<(), UpstreamFetchError> {
    let mut attempt = 1;
    loop {
        let Err((error, retry_after)) = request(url, dest, deadline, https_only, stall) else {
            return Ok(());
        };
        let Some(pause) = (attempt < ATTEMPTS && error.is_transient())
            .then(|| pause(attempt, backoff, retry_after))
            .flatten()
            .filter(|pause| Instant::now() + *pause < deadline)
        else {
            return Err(error);
        };
        attempt += 1;
        on_retry(format_args!(
            "{error}; retrying in {:.1}s (attempt {attempt} of {ATTEMPTS})",
            pause.as_secs_f64()
        ));
        // `on_retry` may block, on a full stderr pipe say.
        std::thread::sleep(pause.min(deadline.saturating_duration_since(Instant::now())));
    }
}

/// The pause before retry `retry`, 1 for the first: `backoff` doubled
/// for each earlier retry and scaled by a random factor in
/// `[0.5, 1.5)`, or the host's `retry_after` when that is longer.
/// `None` when the host asks for more than [`MAX_RETRY_AFTER`].
fn pause(retry: u32, backoff: Duration, retry_after: Option<Duration>) -> Option<Duration> {
    if retry_after.is_some_and(|wait| wait > MAX_RETRY_AFTER) {
        return None;
    }
    let jittered = (backoff * 2_u32.pow(retry - 1)).mul_f64(rand::random_range(0.5..1.5));
    Some(retry_after.map_or(jittered, |wait| wait.max(jittered)))
}

/// `hop`, a URL that a request for `requested` reached, as a diagnostic
/// names it: whole when it is `requested`, and otherwise without its
/// credentials, query or fragment.
fn shown(requested: &str, hop: &str) -> String {
    if hop == requested {
        return hop.to_owned();
    }
    let Ok(mut hop) = url::Url::parse(hop) else {
        return String::from("a URL it was redirected to");
    };
    let _ = hop.set_username("");
    let _ = hop.set_password(None);
    hop.set_query(None);
    hop.set_fragment(None);
    hop.into()
}

/// One request, with its body copied to `dest`.  A failed request
/// carries the host's `Retry-After` when the host sent one in seconds;
/// an HTTP date reads as none, as the registry client reads it.
fn request(
    url: &str,
    dest: &Path,
    deadline: Instant,
    https_only: bool,
    stall: Duration,
) -> Result<(), (UpstreamFetchError, Option<Duration>)> {
    let timed_out = || {
        (
            UpstreamFetchError::TimedOut {
                url: url.to_owned(),
            },
            None,
        )
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(timed_out());
    }
    let agent = ureq::AgentBuilder::new()
        .user_agent(cabin_core::registry::USER_AGENT)
        .https_only(https_only)
        // `ureq` refuses the redirect its limit names.
        .redirects(MAX_REDIRECTS + 1)
        .timeout_connect(CONNECT_TIMEOUT.min(remaining))
        .timeout_read(stall.min(remaining))
        .timeout_write(stall.min(remaining))
        .build();
    // The abandoned exchange never touches `dest`; its response, if one
    // comes, is dropped with the channel.
    let (sender, receiver) = std::sync::mpsc::channel();
    let pending = agent.get(url);
    let no_thread = |error: std::io::Error| {
        let message = format!("{url}: {error}");
        (UpstreamFetchError::Transport { message }, None)
    };
    std::thread::Builder::new()
        .spawn(move || {
            let _ = sender.send(pending.call());
        })
        .map_err(no_thread)?;
    let answer = receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| timed_out())?;
    let response = match answer {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            let retry_after = response
                .header("Retry-After")
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(Duration::from_secs);
            let url = shown(url, response.get_url());
            let error = match status {
                404 | 410 => UpstreamFetchError::NotFound { url, status },
                408 | 429 | 500 | 502 | 503 | 504 => {
                    UpstreamFetchError::Unavailable { url, status }
                }
                _ => UpstreamFetchError::Status { url, status },
            };
            return Err((error, retry_after));
        }
        Err(ureq::Error::Transport(transport)) => {
            let url = url.to_owned();
            let error = match transport.kind() {
                // A redirect to another scheme fails as unknown before
                // `https_only` sees it.
                ureq::ErrorKind::InsecureRequestHttpsOnly | ureq::ErrorKind::UnknownScheme => {
                    UpstreamFetchError::NotHttps { url }
                }
                ureq::ErrorKind::TooManyRedirects => UpstreamFetchError::TooManyRedirects { url },
                // `ureq`'s message quotes a malformed `Location` whole.
                ureq::ErrorKind::InvalidUrl => UpstreamFetchError::BadUrl {
                    message: format!("{url}: {}", transport.kind()),
                },
                _ => UpstreamFetchError::Transport {
                    message: transport.to_string(),
                },
            };
            return Err((error, None));
        }
    };
    let declared = response
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok());
    let url = shown(url, response.get_url());
    copy_capped(
        pumped(response.into_reader(), deadline).map_err(no_thread)?,
        declared,
        &url,
        dest,
        deadline,
        MAX_BYTES,
    )
    .map_err(|error| (error, None))
}

/// `reader` read on a thread of its own, a chunk at a time, so a read
/// still waiting at `deadline` is abandoned with a `TimedOut` error.
///
/// # Errors
/// That of a thread that cannot start.
fn pumped(mut reader: impl Read + Send + 'static, deadline: Instant) -> std::io::Result<impl Read> {
    let (sender, chunks) = std::sync::mpsc::sync_channel(4);
    std::thread::Builder::new().spawn(move || {
        loop {
            let mut chunk = vec![0_u8; 64 * 1024];
            let read = reader.read(&mut chunk).map(|read| {
                chunk.truncate(read);
                chunk
            });
            let last = !matches!(&read, Ok(chunk) if !chunk.is_empty());
            if sender.send(read).is_err() || last {
                break;
            }
        }
    })?;
    Ok(Pumped {
        chunks,
        chunk: std::io::Cursor::new(Vec::new()),
        deadline,
    })
}

struct Pumped {
    chunks: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    chunk: std::io::Cursor<Vec<u8>>,
    deadline: Instant,
}

impl Read for Pumped {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.chunk.position() == self.chunk.get_ref().len() as u64 {
            let wait = self.deadline.saturating_duration_since(Instant::now());
            self.chunk = std::io::Cursor::new(match self.chunks.recv_timeout(wait) {
                Ok(chunk) => chunk?,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(std::io::ErrorKind::TimedOut.into());
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(std::io::Error::other("the transfer ended without its end"));
                }
            });
        }
        self.chunk.read(buffer)
    }
}

/// The response body to `dest`, refusing the size cap on the declared
/// length *and* on what actually arrives - a server may understate
/// `Content-Length`, or send none at all.  Split from the request
/// because a response needs a live socket: the cap and the deadline are
/// proven over plain readers.
fn copy_capped(
    mut reader: impl Read,
    declared: Option<u64>,
    url: &str,
    dest: &Path,
    deadline: Instant,
    cap: u64,
) -> Result<(), UpstreamFetchError> {
    let too_large = || UpstreamFetchError::TooLarge {
        url: url.to_owned(),
    };
    let io = |source| UpstreamFetchError::Io {
        path: dest.to_path_buf(),
        source,
    };
    if declared.is_some_and(|declared| declared > cap) {
        return Err(too_large());
    }
    let mut file = File::create(dest).map_err(io)?;
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let read = reader.read(&mut buffer).map_err(|err| {
            if err.kind() == std::io::ErrorKind::TimedOut && Instant::now() >= deadline {
                UpstreamFetchError::TimedOut {
                    url: url.to_owned(),
                }
            } else {
                UpstreamFetchError::Transport {
                    message: format!("{url}: {err}"),
                }
            }
        })?;
        if read == 0 {
            return Ok(());
        }
        total += u64::try_from(read).unwrap_or(u64::MAX);
        if total > cap {
            return Err(too_large());
        }
        if Instant::now() >= deadline {
            return Err(UpstreamFetchError::TimedOut {
                url: url.to_owned(),
            });
        }
        file.write_all(&buffer[..read]).map_err(io)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;
    use std::sync::{Arc, Mutex};

    fn soon() -> Instant {
        Instant::now() + Duration::from_mins(1)
    }

    /// What a route answers: a status, at most one header, and a body.
    type Answer = (u16, Option<(&'static str, String)>, &'static str);

    /// A loopback server answering each request with `respond`'s
    /// [`Answer`] for its path and for the count of requests before it;
    /// the tests reach it through [`fetch_with`] with the scheme rule
    /// off.
    fn serve(
        respond: impl Fn(&str, &str, usize) -> Answer + Send + 'static,
    ) -> (Arc<tiny_http::Server>, String) {
        let server =
            Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind tiny_http on loopback"));
        let base = format!(
            "http://{}",
            server.server_addr().to_ip().expect("an address")
        );
        let (listener, origin) = (Arc::clone(&server), base.clone());
        std::thread::spawn(move || {
            let mut earlier = 0;
            while let Ok(request) = listener.recv() {
                let (status, header, body) = respond(&origin, request.url(), earlier);
                earlier += 1;
                let mut response = tiny_http::Response::from_string(body).with_status_code(status);
                if let Some((name, value)) = header {
                    response.add_header(
                        tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes())
                            .expect("a header"),
                    );
                }
                let _ = request.respond(response);
            }
        });
        (server, base)
    }

    fn routes(origin: &str, path: &str, _: usize) -> Answer {
        let location = |to: String| Some(("Location", to));
        match path {
            "/moved" => (302, location(format!("{origin}/archive")), ""),
            "/archive" => (200, None, "the archive"),
            "/relative" => (302, location("archive".to_owned()), ""),
            "/elsewhere" => (302, location("ftp://example.com/archive".to_owned()), ""),
            "/later" => (429, Some(("Retry-After", "3600".to_owned())), ""),
            _ => match path.rsplit_once('/').map(|(dir, n)| (dir, n.parse())) {
                // `/hops/<n>` is `n` redirects away from the archive.
                Some(("/hops", Ok(0))) => (200, None, "the archive"),
                Some(("/hops", Ok(left))) => {
                    (302, location(format!("{origin}/hops/{}", left - 1)), "")
                }
                Some(("/status", Ok(status))) => (status, None, ""),
                _ => (404, None, ""),
            },
        }
    }

    /// [`fetch_with`] `url` into `dest` without pausing between
    /// attempts, with the notice of each retry.
    fn fetch_noting(url: &str, dest: &Path) -> (Result<(), UpstreamFetchError>, Vec<String>) {
        fetch_stalling_after(url, dest, soon(), STALL_TIMEOUT)
    }

    /// [`fetch_noting`] with the deadline and the stall timeout given.
    fn fetch_stalling_after(
        url: &str,
        dest: &Path,
        deadline: Instant,
        stall: Duration,
    ) -> (Result<(), UpstreamFetchError>, Vec<String>) {
        let mut notices = Vec::new();
        let result = fetch_with(
            url,
            dest,
            deadline,
            false,
            Duration::ZERO,
            stall,
            &mut |notice| {
                notices.push(notice.to_string());
            },
        );
        (result, notices)
    }

    /// [`fetch_mirrored`] over loopback `http`, without pausing between
    /// attempts, with each warning. Keep the production stall timeout so
    /// only the mirror's share of the deadline cuts short a slow reply.
    fn fetch_mirrored_noting(
        mirrors: &[String],
        sha256: &str,
        url: &str,
        dest: &Path,
        deadline: Instant,
    ) -> (Result<(), UpstreamFetchError>, Vec<String>) {
        let mut notices = Vec::new();
        let mut warn = |notice: fmt::Arguments<'_>| notices.push(notice.to_string());
        let result = fetch_from_sources(
            mirrors,
            sha256,
            deadline,
            &mut warn,
            Instant::now,
            mirror_request(dest, false),
            |until, warn| fetch_with(url, dest, until, false, Duration::ZERO, STALL_TIMEOUT, warn),
        );
        (result, notices)
    }

    /// The SHA-256 a pin names `bytes` by.
    fn pin(bytes: &[u8]) -> String {
        cabin_core::hash::hash_reader(bytes).expect("hashing bytes")
    }

    /// The mirrors are asked in order and the first that holds the
    /// archive serves it, so upstream is never asked; one that does not
    /// hold it is passed over without a warning.
    #[test]
    fn a_mirror_that_holds_the_archive_spares_upstream() {
        let sha256 = pin(b"the archive");
        let log = Arc::new(Mutex::new(Vec::new()));
        let (server, base) = serve({
            let (log, held) = (Arc::clone(&log), format!("/two/{sha256}"));
            move |_, path, _| {
                log.lock().expect("the log").push(path.to_owned());
                if path == held {
                    (200, None, "the archive")
                } else {
                    (404, None, "")
                }
            }
        });
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let dest = dir.path().join("archive");
        std::fs::write(&dest, b"a longer partial download").expect("a previous attempt");
        let mirrors = [
            format!("{base}/one/{{sha256}}"),
            format!("{base}/two/{{sha256}}"),
        ];
        let upstream = format!("{base}/archive");

        // The second mirror has the right bytes. An expired cutoff must
        // reach the HTTP request and hand off to the expired upstream.
        let (result, notices) =
            fetch_mirrored_noting(&mirrors[1..], &sha256, &upstream, &dest, Instant::now());
        assert_matches!(result, Err(UpstreamFetchError::TimedOut { url }) if url == upstream);
        assert_matches!(notices.as_slice(), [only] if only.contains("/two/") && only.contains("did not answer in time"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"a longer partial download");

        let (result, notices) = fetch_mirrored_noting(&mirrors, &sha256, &upstream, &dest, soon());
        result.expect("the archive");
        assert!(notices.is_empty(), "{notices:?}");
        assert_eq!(
            std::fs::read(&dest).expect("the stored file"),
            b"the archive"
        );
        assert_eq!(
            *log.lock().expect("the log"),
            [format!("/one/{sha256}"), format!("/two/{sha256}")]
        );
        server.unblock();
    }

    /// A mirror that fails is asked once, and one that serves other
    /// bytes is not believed; each is named in a warning, and upstream,
    /// with its retries, serves the archive.
    #[test]
    fn a_mirror_that_fails_or_serves_other_bytes_is_passed_over() {
        let sha256 = pin(b"the archive");
        let log = Arc::new(Mutex::new(Vec::new()));
        let (server, base) = serve({
            let log = Arc::clone(&log);
            move |_, path, _| {
                let mut log = log.lock().expect("the log");
                log.push(path.to_owned());
                if path.starts_with("/down/") {
                    (302, Some(("Location", "/signed?sig=secret".to_owned())), "")
                } else if path.starts_with("/signed") {
                    (503, None, "")
                } else if path.starts_with("/wrong/") {
                    (200, None, "other bytes")
                } else if log.iter().filter(|asked| *asked == "/archive").count() == 1 {
                    (503, None, "")
                } else {
                    (200, None, "the archive")
                }
            }
        });
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let dest = dir.path().join("archive");
        let mirrors = [
            format!("{base}/down/{{sha256}}"),
            format!("{base}/wrong/{{sha256}}"),
        ];
        let (result, notices) =
            fetch_mirrored_noting(&mirrors, &sha256, &format!("{base}/archive"), &dest, soon());
        result.expect("the archive");
        assert_eq!(
            std::fs::read(&dest).expect("the stored file"),
            b"the archive"
        );
        assert_eq!(
            *log.lock().expect("the log"),
            [
                format!("/down/{sha256}"),
                "/signed?sig=secret".to_owned(),
                format!("/wrong/{sha256}"),
                "/archive".to_owned(),
                "/archive".to_owned(),
            ]
        );
        assert_eq!(notices.len(), 3, "{notices:?}");
        assert!(notices[0].contains("/down/") && notices[0].contains("answered HTTP 503"));
        assert!(!notices[0].contains("secret"), "{notices:?}");
        assert!(notices[1].contains("/wrong/") && notices[1].contains("do not hash to the pin"));
        assert!(notices[2].contains("retrying"), "{notices:?}");
        server.unblock();
    }

    /// The mirror's half has elapsed but the origin still has time.
    /// Both would serve the pinned bytes if asked.
    #[test]
    fn an_expired_mirror_share_leaves_the_origin_reachable() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (server, base) = serve({
            let log = Arc::clone(&log);
            move |_, path, _| {
                log.lock().unwrap().push(path.to_owned());
                (200, None, "the archive")
            }
        });
        let dir = assert_fs::TempDir::new().unwrap();
        let dest = dir.path().join("archive");
        let mut notices = Vec::new();
        let now = Instant::now();
        let start = now.checked_sub(Duration::from_secs(30)).unwrap();
        let deadline = now + Duration::from_secs(20);
        fetch_from_sources(
            &[format!("{base}/mirror")],
            &pin(b"the archive"),
            deadline,
            &mut |notice| notices.push(notice.to_string()),
            || start,
            mirror_request(&dest, false),
            |until, warn| {
                fetch_with(
                    &format!("{base}/origin"),
                    &dest,
                    until,
                    false,
                    Duration::ZERO,
                    STALL_TIMEOUT,
                    warn,
                )
            },
        )
        .unwrap();
        assert_matches!(notices.as_slice(), [only] if only.contains("/mirror did not answer in time"));
        assert_eq!(*log.lock().unwrap(), ["/origin"]);
        assert_eq!(std::fs::read(&dest).unwrap(), b"the archive");
        server.unblock();
    }

    /// A quick miss leaves more time for later mirrors. A timeout must
    /// still leave upstream its half of the original budget.
    #[test]
    fn a_hanging_mirror_leaves_the_later_sources_their_time() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mirrors = ["early".to_owned(), "slow".to_owned(), "last".to_owned()];
        let sha256 = pin(b"the archive");
        for hit in [false, true] {
            let clock = std::cell::Cell::new(start);
            let mut requests = Vec::new();
            let mut origin = None;
            let mut notices = Vec::new();
            let result = fetch_from_sources(
                &mirrors,
                &sha256,
                at(24),
                &mut |notice| notices.push(notice.to_string()),
                || clock.get(),
                |url, cutoff| {
                    requests.push((url.to_owned(), cutoff));
                    if url == "slow" {
                        clock.set(cutoff);
                        return Err(UpstreamFetchError::TimedOut { url: url.into() });
                    }
                    if url == "last" && hit {
                        return Ok(sha256.clone());
                    }
                    clock.set(clock.get() + Duration::from_secs(2));
                    Err(UpstreamFetchError::NotFound {
                        url: url.into(),
                        status: 404,
                    })
                },
                |until, _| {
                    origin = Some(until);
                    Err(UpstreamFetchError::NotFound {
                        url: "upstream".into(),
                        status: 410,
                    })
                },
            );
            assert_eq!(
                requests,
                [
                    ("early".to_owned(), at(4)),
                    ("slow".to_owned(), at(7)),
                    ("last".to_owned(), at(12)),
                ]
            );
            assert_matches!(notices.as_slice(), [only] if only.contains("slow did not answer in time"));
            if hit {
                result.unwrap();
                assert_eq!(origin, None);
            } else {
                assert_eq!(origin, Some(at(24)));
                assert_matches!(result, Err(UpstreamFetchError::NotFound { url, status: 410 }) if url == "upstream");
            }
        }
    }

    /// An error names a URL a redirect led to without its credentials or
    /// its query, which may carry a signature: one that answers with a
    /// failure, one whose body breaks off, and one that does not parse.
    #[test]
    fn a_redirect_target_is_named_without_its_query() {
        let cut = serve_raw(|stream| {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nab");
            // Shutting down the unread request can reset the connection on
            // Windows before the client receives the status line.
            let _ = stream.shutdown(std::net::Shutdown::Write);
        });
        let (server, base) = serve(move |origin, path, count| {
            let location = |to: String| Some(("Location", to));
            match path {
                "/to-gone" => {
                    let signed = origin.replacen("://", "://user:secret@", 1);
                    (302, location(format!("{signed}/gone?sig=secret")), "")
                }
                "/to-cut" => (302, location(format!("{cut}/cut?sig=secret")), ""),
                "/to-malformed" => (302, location("https://a:99999/x?sig=secret".to_owned()), ""),
                _ => routes(origin, path, count),
            }
        });
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let dest = dir.path().join("archive");
        let (result, _) = fetch_noting(&format!("{base}/to-gone"), &dest);
        let error = result.expect_err("a missing archive");
        assert_matches!(error, UpstreamFetchError::NotFound { .. });
        assert!(error.to_string().contains("/gone was not found"), "{error}");
        assert!(!error.to_string().contains("secret"), "{error}");
        let (result, notices) = fetch_noting(&format!("{base}/to-cut"), &dest);
        let error = result.expect_err("a body that breaks off");
        assert_matches!(error, UpstreamFetchError::Transport { .. });
        assert!(error.to_string().contains("/cut:"), "{error}");
        assert_eq!(notices.len(), 2, "{notices:?}");
        for diagnostic in notices.iter().chain([&error.to_string()]) {
            assert!(!diagnostic.contains("secret"), "{diagnostic}");
        }
        let (result, _) = fetch_noting(&format!("{base}/to-malformed"), &dest);
        let error = result.expect_err("a malformed redirect");
        assert_matches!(error, UpstreamFetchError::BadUrl { .. });
        assert!(!error.to_string().contains("secret"), "{error}");
        server.unblock();
    }

    /// A loopback server that answers each connection through
    /// `answer`, which may stall or drip, without reading the request;
    /// the connection stays open until the test ends.
    fn serve_raw(answer: fn(&mut std::net::TcpStream)) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind on loopback");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                std::thread::spawn(move || {
                    answer(&mut stream);
                    loop {
                        std::thread::park();
                    }
                });
            }
        });
        base
    }

    /// A transfer that stops moving fails once nothing has arrived for
    /// the stall timeout, long before the deadline, so the retries still
    /// run; under the deadline alone the first request would have taken
    /// all of it.
    #[test]
    fn a_stalled_transfer_fails_at_the_stall_timeout_and_is_retried() {
        let base = serve_raw(|stream| {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npartial");
        });
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let (result, notices) = fetch_stalling_after(
            &format!("{base}/archive"),
            &dir.path().join("archive"),
            soon(),
            Duration::from_millis(300),
        );
        assert_matches!(result, Err(UpstreamFetchError::Transport { .. }));
        assert_eq!(notices.len(), 2, "{notices:?}");
    }

    /// A transfer that keeps moving outlives the stall timeout.
    #[test]
    fn a_slow_transfer_that_keeps_moving_completes() {
        let base = serve_raw(|stream| {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\n\r\n");
            for _ in 0..15 {
                std::thread::sleep(Duration::from_millis(100));
                let _ = stream.write_all(b"a");
            }
        });
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let dest = dir.path().join("archive");
        let (result, notices) = fetch_stalling_after(
            &format!("{base}/archive"),
            &dest,
            soon(),
            Duration::from_secs(1),
        );
        result.expect("the slow archive");
        assert!(notices.is_empty(), "{notices:?}");
        assert_eq!(std::fs::read(&dest).expect("the stored file"), [b'a'; 15]);
    }

    /// A host that drips its headers, a byte at a time inside the stall
    /// timeout, is held to the deadline.
    #[test]
    fn a_dripping_answer_is_held_to_the_deadline() {
        let base = serve_raw(|stream| {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nX-Drip: ");
            // Long past the deadline, then a stall, which the stall
            // timeout alone would report as a failed transfer.
            for _ in 0..100 {
                std::thread::sleep(Duration::from_millis(100));
                let _ = stream.write_all(b"a");
            }
        });
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let (result, notices) = fetch_stalling_after(
            &format!("{base}/archive"),
            &dir.path().join("archive"),
            Instant::now() + Duration::from_secs(2),
            Duration::from_secs(1),
        );
        assert_matches!(result, Err(UpstreamFetchError::TimedOut { .. }));
        assert!(notices.is_empty(), "{notices:?}");
    }

    /// A read of the body that does not return, a chunk extension
    /// dripping a byte at a time inside the stall timeout, is held to the
    /// deadline.
    #[test]
    fn a_body_read_that_does_not_return_is_held_to_the_deadline() {
        let base = serve_raw(|stream| {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1;");
            // Past the deadline, then a malformed end, which a read
            // left to itself would report as a failed transfer.
            for _ in 0..30 {
                std::thread::sleep(Duration::from_millis(100));
                let _ = stream.write_all(b"a");
            }
            let _ = stream.shutdown(std::net::Shutdown::Both);
        });
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let (result, notices) = fetch_stalling_after(
            &format!("{base}/archive"),
            &dir.path().join("archive"),
            Instant::now() + Duration::from_secs(2),
            Duration::from_secs(1),
        );
        assert_matches!(result, Err(UpstreamFetchError::TimedOut { .. }));
        assert!(notices.is_empty(), "{notices:?}");
    }

    #[test]
    fn an_absolute_or_a_relative_redirect_is_followed_to_the_archive() {
        let (server, base) = serve(routes);
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        for path in ["/moved", "/relative"] {
            let dest = dir.path().join("archive");
            fetch_noting(&format!("{base}{path}"), &dest)
                .0
                .expect("the archive");
            assert_eq!(
                std::fs::read(&dest).expect("the stored file"),
                b"the archive"
            );
            std::fs::remove_file(&dest).expect("remove the stored file");
        }
        server.unblock();
    }

    /// The public entry point sends no request to a plain `http` URL,
    /// which the same server would answer with the archive, nor follows
    /// a redirect to another scheme, and retries neither.
    #[test]
    fn a_url_that_is_not_https_is_refused() {
        let (server, base) = serve(routes);
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let dest = dir.path().join("archive");
        let result = fetch(&format!("{base}/archive"), &dest, soon(), &mut |notice| {
            panic!("retried: {notice}")
        });
        assert_matches!(result, Err(UpstreamFetchError::NotHttps { .. }));
        assert!(!dest.exists());
        let (result, notices) = fetch_noting(&format!("{base}/elsewhere"), &dest);
        assert_matches!(result, Err(UpstreamFetchError::NotHttps { .. }));
        assert!(notices.is_empty());
        server.unblock();
    }

    #[test]
    fn the_last_redirect_followed_is_the_tenth() {
        let (server, base) = serve(routes);
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let dest = dir.path().join("archive");
        fetch_noting(&format!("{base}/hops/10"), &dest)
            .0
            .expect("ten redirects");
        let (result, notices) = fetch_noting(&format!("{base}/hops/11"), &dest);
        assert_matches!(result, Err(UpstreamFetchError::TooManyRedirects { .. }));
        assert!(notices.is_empty());
        server.unblock();
    }

    /// A mirror and the archive's own URL are held to `https`: neither
    /// is asked over `http`, and the mirror's failure is only a warning.
    #[test]
    fn a_mirrored_fetch_asks_nobody_over_cleartext() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (server, base) = serve({
            let log = Arc::clone(&log);
            move |_, path, _| {
                log.lock().unwrap().push(path.to_owned());
                (200, None, "the archive")
            }
        });
        let dir = assert_fs::TempDir::new().unwrap();
        let (dest, sha256) = (dir.path().join("archive"), pin(b"the archive"));
        let mirror = format!("{base}/mirror/{{sha256}}");
        let upstream = format!("{base}/upstream");
        let mut notices = Vec::new();
        let result = fetch_mirrored(
            &[mirror],
            &sha256,
            &upstream,
            &dest,
            soon(),
            &mut |notice| notices.push(notice.to_string()),
        );
        assert_matches!(result, Err(UpstreamFetchError::NotHttps { url }) if url == upstream);
        assert_matches!(notices.as_slice(), [only] if only.contains(&format!("{base}/mirror/{sha256}")));
        assert_eq!(*log.lock().unwrap(), Vec::<String>::new());
        server.unblock();
    }

    /// No other source can help when the archive cannot be written.
    #[test]
    fn a_destination_that_cannot_be_written_ends_the_fetch() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (server, base) = serve({
            let log = Arc::clone(&log);
            move |_, path, _| {
                log.lock().unwrap().push(path.to_owned());
                (200, None, "the archive")
            }
        });
        let dir = assert_fs::TempDir::new().unwrap();
        let mirrors = [format!("{base}/one"), format!("{base}/two")];
        // A directory is not a file that a download can replace.
        let (result, notices) = fetch_mirrored_noting(
            &mirrors,
            &pin(b"the archive"),
            &format!("{base}/upstream"),
            dir.path(),
            soon(),
        );
        assert_matches!(result, Err(UpstreamFetchError::Io { path, .. }) if path == dir.path());
        assert!(notices.is_empty(), "{notices:?}");
        let asked = log.lock().unwrap();
        assert!(asked.iter().all(|path| path == "/one"), "{asked:?}");
        drop(asked);
        server.unblock();
    }

    /// A removed archive, a refused request and a host that asks for
    /// more than a minute fail at once; a throttled or failing host is
    /// asked [`ATTEMPTS`] times and its last answer is the error.
    #[test]
    fn only_a_failure_that_may_pass_is_retried() {
        let (server, base) = serve(routes);
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let fetched = |path: &str| fetch_noting(&format!("{base}{path}"), &dir.path().join("a"));
        for status in [404, 410] {
            let (result, notices) = fetched(&format!("/status/{status}"));
            assert_matches!(
                result,
                Err(UpstreamFetchError::NotFound { status: got, .. }) if got == status
            );
            assert!(notices.is_empty());
        }
        for status in [400, 403, 501] {
            let (result, notices) = fetched(&format!("/status/{status}"));
            assert_matches!(
                result,
                Err(UpstreamFetchError::Status { status: got, .. }) if got == status
            );
            assert!(notices.is_empty());
        }
        let (result, notices) = fetched("/later");
        assert_matches!(
            result,
            Err(UpstreamFetchError::Unavailable { status: 429, .. })
        );
        assert!(notices.is_empty());
        for status in [408, 429, 500, 502, 503, 504] {
            let (result, notices) = fetched(&format!("/status/{status}"));
            assert_matches!(
                result,
                Err(UpstreamFetchError::Unavailable { status: got, .. }) if got == status
            );
            assert_eq!(notices.len(), 2, "{notices:?}");
            assert!(notices[1].ends_with("(attempt 3 of 3)"), "{notices:?}");
        }
        server.unblock();
    }

    #[test]
    fn a_host_that_recovers_delivers_the_archive_on_a_retry() {
        let (server, base) = serve(|_, _, earlier| match earlier {
            0 => (502, None, ""),
            1 => (503, Some(("Retry-After", "0".to_owned())), ""),
            _ => (200, None, "the archive"),
        });
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let dest = dir.path().join("archive");
        let (result, notices) = fetch_noting(&format!("{base}/archive"), &dest);
        result.expect("the third answer");
        assert_eq!(
            std::fs::read(&dest).expect("the stored file"),
            b"the archive"
        );
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert!(notices[0].contains("(HTTP 502)"), "{notices:?}");
        server.unblock();
    }

    /// A host that closes the connection before it answers is the
    /// network failing, retried like a failing host.
    #[test]
    fn a_dropped_connection_is_retried() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind on loopback");
        let url = format!(
            "http://{}/archive",
            listener.local_addr().expect("an address")
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                drop(stream);
            }
        });
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let (result, notices) = fetch_noting(&url, &dir.path().join("archive"));
        assert_matches!(result, Err(UpstreamFetchError::Transport { .. }));
        assert_eq!(notices.len(), 2, "{notices:?}");
    }

    /// A pause that would end past the deadline is not taken.
    #[test]
    fn no_retry_runs_past_the_deadline() {
        let (server, base) = serve(routes);
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let result = fetch_with(
            &format!("{base}/status/500"),
            &dir.path().join("archive"),
            soon(),
            false,
            Duration::from_mins(10),
            STALL_TIMEOUT,
            &mut |notice| panic!("retried: {notice}"),
        );
        assert_matches!(
            result,
            Err(UpstreamFetchError::Unavailable { status: 500, .. })
        );
        server.unblock();
    }

    /// Its error code says that the command can be run again later.
    #[test]
    fn a_timeout_may_pass() {
        let url = String::from("https://example.com/a");
        assert!(UpstreamFetchError::TimedOut { url }.is_transient());
    }

    #[test]
    fn a_body_arrives_whole_through_small_reads() {
        // Several of the 64 KiB chunks that the thread reads ahead.
        let body: Vec<u8> = (0..=250).cycle().take(200_000).collect();
        let mut reader = pumped(std::io::Cursor::new(body.clone()), soon()).unwrap();
        let (mut arrived, mut part) = (Vec::new(), [0; 7]);
        loop {
            match reader.read(&mut part).unwrap() {
                0 => break,
                read => arrived.extend_from_slice(&part[..read]),
            }
        }
        assert!(arrived == body);
    }

    /// Only the empty chunk is the end of the body.
    #[test]
    fn a_body_whose_thread_is_gone_is_not_complete() {
        let (sender, chunks) = std::sync::mpsc::sync_channel(2);
        sender.send(Ok(b"part".to_vec())).unwrap();
        let mut reader = Pumped {
            chunks,
            chunk: std::io::Cursor::new(Vec::new()),
            deadline: soon(),
        };
        let mut part = [0; 8];
        assert_eq!(reader.read(&mut part).unwrap(), 4);
        drop(sender);
        let err = reader.read(&mut part).unwrap_err();
        assert_ne!(err.kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn the_pause_doubles_around_the_backoff_and_yields_to_a_longer_retry_after() {
        let backoff = Duration::from_secs(2);
        for _ in 0..100 {
            let first = pause(1, backoff, None).expect("a pause");
            assert!((Duration::from_secs(1)..Duration::from_secs(3)).contains(&first));
            let second = pause(2, backoff, None).expect("a pause");
            assert!((Duration::from_secs(2)..Duration::from_secs(6)).contains(&second));
            let short = pause(1, backoff, Some(Duration::ZERO)).expect("a pause");
            assert!(short >= Duration::from_secs(1));
        }
        assert_eq!(
            pause(1, backoff, Some(MAX_RETRY_AFTER)),
            Some(MAX_RETRY_AFTER)
        );
        assert_eq!(
            pause(1, backoff, Some(MAX_RETRY_AFTER + Duration::from_secs(1))),
            None
        );
    }

    /// The size cap fires on an overstated `Content-Length` before a
    /// byte moves and on the counted bytes as they arrive, and the
    /// whole-transfer deadline lives inside the same loop.  The caps
    /// here are small stand-ins for [`MAX_BYTES`].
    #[test]
    fn the_copy_refuses_the_cap_and_the_deadline() {
        struct Unread;
        impl Read for Unread {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                panic!("the body is read");
            }
        }

        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let path = dir.path().join("archive");
        let copy = |reader: &mut dyn Read, declared, deadline, cap| {
            copy_capped(
                reader,
                declared,
                "https://example.com/a",
                &path,
                deadline,
                cap,
            )
        };
        // Declared over the cap: refused before a byte moves.
        assert_matches!(
            copy(&mut Unread, Some(9), soon(), 8),
            Err(UpstreamFetchError::TooLarge { .. })
        );
        // Understated declaration: the count catches what arrives, and
        // so does a body that declared nothing at all.
        for declared in [Some(1), None] {
            assert_matches!(
                copy(&mut std::io::repeat(0).take(9), declared, soon(), 8),
                Err(UpstreamFetchError::TooLarge { .. })
            );
        }
        // Under the cap: the bytes land.
        copy(&mut std::io::repeat(7).take(8), None, soon(), 8).expect("under the cap");
        assert_eq!(std::fs::read(&path).expect("the stored file"), [7; 8]);
        // A deadline already passed stops a transfer that still has
        // bytes - but an empty body completes: there is no read left to
        // run out of time.
        let passed = Instant::now();
        assert_matches!(
            copy(&mut std::io::repeat(0).take(9), None, passed, 100),
            Err(UpstreamFetchError::TimedOut { .. })
        );
        copy(&mut std::io::empty(), None, passed, 8).expect("an empty body");
    }
}
