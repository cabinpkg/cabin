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
//! that answered with it.  The deadline is the request's: `ureq`
//! carries it across the hops and into every read of the response, and
//! the body copy checks it again, so a slow-dripping body cannot
//! outlive it.  `ureq` leaves DNS resolution outside it, applies it to
//! each read of a TLS handshake rather than to the handshake as a
//! whole, and holds a connect to the connect timeout alone, so a
//! redirect's connect may end that much after it.
//!
//! Destination addresses are not filtered.  A host on an internal
//! network is reached only over `https` with a certificate the
//! compiled-in roots accept, by a `GET` that carries nothing of the
//! user's and whose body is discarded unless it hashes to the pin.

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

/// How long a client gives one archive.  The registry verifier passes
/// what is left of its own budget instead.
pub const TRANSFER_CAP: Duration = Duration::from_mins(10);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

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

    /// `message` starts with the URL.
    #[error("could not fetch {}", escape_control_chars(message))]
    Transport { message: String },

    #[error("{} is larger than {MAX_BYTES} bytes", escape_control_chars(url))]
    TooLarge { url: String },

    #[error("{} did not arrive in time", escape_control_chars(url))]
    TimedOut { url: String },

    #[error("failed to write {}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// `GET` the archive at `url` into the file `dest`, which is created or
/// truncated, finishing before `deadline`.  A failure may leave a
/// partial `dest`, so callers download beside the place they keep the
/// archive and move it there once its checksum holds.
///
/// # Errors
/// See [`UpstreamFetchError`].
pub fn fetch(url: &str, dest: &Path, deadline: Instant) -> Result<(), UpstreamFetchError> {
    fetch_with(url, dest, deadline, true)
}

/// [`fetch`] with the scheme rule switchable, so tests can reach a
/// loopback `http` server through the same code.
fn fetch_with(
    url: &str,
    dest: &Path,
    deadline: Instant,
    https_only: bool,
) -> Result<(), UpstreamFetchError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(UpstreamFetchError::TimedOut {
            url: url.to_owned(),
        });
    }
    let agent = ureq::AgentBuilder::new()
        .user_agent(cabin_core::registry::USER_AGENT)
        .https_only(https_only)
        // `ureq` refuses the redirect its limit names.
        .redirects(MAX_REDIRECTS + 1)
        // The first connect may not spend more than what is left of
        // the transfer.
        .timeout_connect(CONNECT_TIMEOUT.min(remaining))
        .build();
    let response = match agent.get(url).timeout(remaining).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            let url = response.get_url().to_owned();
            return Err(match status {
                404 | 410 => UpstreamFetchError::NotFound { url, status },
                429 | 503 => UpstreamFetchError::Unavailable { url, status },
                _ => UpstreamFetchError::Status { url, status },
            });
        }
        Err(ureq::Error::Transport(transport)) => {
            let url = url.to_owned();
            return Err(match transport.kind() {
                ureq::ErrorKind::InsecureRequestHttpsOnly => UpstreamFetchError::NotHttps { url },
                ureq::ErrorKind::TooManyRedirects => UpstreamFetchError::TooManyRedirects { url },
                _ => UpstreamFetchError::Transport {
                    message: transport.to_string(),
                },
            });
        }
    };
    let declared = response
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok());
    let url = response.get_url().to_owned();
    copy_capped(
        response.into_reader(),
        declared,
        &url,
        dest,
        deadline,
        MAX_BYTES,
    )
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
        let read = reader
            .read(&mut buffer)
            .map_err(|err| UpstreamFetchError::Transport {
                message: format!("{url}: {err}"),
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
    use std::sync::Arc;

    fn soon() -> Instant {
        Instant::now() + Duration::from_mins(1)
    }

    /// A loopback server answering each path with `respond`'s status,
    /// `Location` and body; the tests reach it through [`fetch_with`]
    /// with the scheme rule off.
    fn serve(
        respond: fn(&str, &str) -> (u16, Option<String>, &'static str),
    ) -> (Arc<tiny_http::Server>, String) {
        let server =
            Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind tiny_http on loopback"));
        let base = format!(
            "http://{}",
            server.server_addr().to_ip().expect("an address")
        );
        let (listener, origin) = (Arc::clone(&server), base.clone());
        std::thread::spawn(move || {
            while let Ok(request) = listener.recv() {
                let (status, location, body) = respond(&origin, request.url());
                let mut response = tiny_http::Response::from_string(body).with_status_code(status);
                if let Some(location) = location {
                    response.add_header(
                        tiny_http::Header::from_bytes(&b"Location"[..], location.as_bytes())
                            .expect("a header"),
                    );
                }
                let _ = request.respond(response);
            }
        });
        (server, base)
    }

    fn routes(origin: &str, path: &str) -> (u16, Option<String>, &'static str) {
        match path {
            "/moved" => (302, Some(format!("{origin}/archive")), ""),
            "/archive" => (200, None, "the archive"),
            "/relative" => (302, Some("archive".to_owned()), ""),
            "/throttled" => (429, None, ""),
            "/broken" => (500, None, ""),
            // `/hops/<n>` is `n` redirects away from the archive.
            _ => match path.strip_prefix("/hops/").map(str::parse::<usize>) {
                Some(Ok(0)) => (200, None, "the archive"),
                Some(Ok(left)) => (302, Some(format!("{origin}/hops/{}", left - 1)), ""),
                _ => (404, None, ""),
            },
        }
    }

    #[test]
    fn an_absolute_or_a_relative_redirect_is_followed_to_the_archive() {
        let (server, base) = serve(routes);
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        for path in ["/moved", "/relative"] {
            let dest = dir.path().join("archive");
            fetch_with(&format!("{base}{path}"), &dest, soon(), false).expect("the archive");
            assert_eq!(
                std::fs::read(&dest).expect("the stored file"),
                b"the archive"
            );
            std::fs::remove_file(&dest).expect("remove the stored file");
        }
        server.unblock();
    }

    /// The public entry point sends no request to a plain `http` URL,
    /// which the same server would answer with the archive.
    #[test]
    fn a_plain_http_url_is_refused() {
        let (server, base) = serve(routes);
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let dest = dir.path().join("archive");
        let result = fetch(&format!("{base}/archive"), &dest, soon());
        assert!(
            matches!(result, Err(UpstreamFetchError::NotHttps { .. })),
            "{result:?}"
        );
        assert!(!dest.exists());
        server.unblock();
    }

    #[test]
    fn the_last_redirect_followed_is_the_tenth() {
        let (server, base) = serve(routes);
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let dest = dir.path().join("archive");
        fetch_with(&format!("{base}/hops/10"), &dest, soon(), false).expect("ten redirects");
        let result = fetch_with(&format!("{base}/hops/11"), &dest, soon(), false);
        assert!(
            matches!(result, Err(UpstreamFetchError::TooManyRedirects { .. })),
            "{result:?}"
        );
        server.unblock();
    }

    #[test]
    fn a_removed_archive_a_throttled_host_and_a_failing_one_read_differently() {
        let (server, base) = serve(routes);
        let dir = assert_fs::TempDir::new().expect("a scratch directory");
        let fetched = |path: &str| {
            fetch_with(
                &format!("{base}{path}"),
                &dir.path().join("archive"),
                soon(),
                false,
            )
        };
        assert!(matches!(
            fetched("/gone"),
            Err(UpstreamFetchError::NotFound { status: 404, .. })
        ));
        assert!(matches!(
            fetched("/throttled"),
            Err(UpstreamFetchError::Unavailable { status: 429, .. })
        ));
        assert!(matches!(
            fetched("/broken"),
            Err(UpstreamFetchError::Status { status: 500, .. })
        ));
        server.unblock();
    }

    /// The size cap fires on an overstated `Content-Length` before a
    /// byte moves and on the counted bytes as they arrive, and the
    /// whole-transfer deadline lives inside the same loop.  The caps
    /// here are small stand-ins for [`MAX_BYTES`].
    #[test]
    fn the_copy_refuses_the_cap_and_the_deadline() {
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
        assert!(matches!(
            copy(&mut std::io::empty(), Some(9), soon(), 8),
            Err(UpstreamFetchError::TooLarge { .. })
        ));
        // Understated declaration: the count catches what arrives, and
        // so does a body that declared nothing at all.
        for declared in [Some(1), None] {
            assert!(matches!(
                copy(&mut std::io::repeat(0).take(9), declared, soon(), 8),
                Err(UpstreamFetchError::TooLarge { .. })
            ));
        }
        // Under the cap: the bytes land.
        copy(&mut std::io::repeat(7).take(8), None, soon(), 8).expect("under the cap");
        assert_eq!(std::fs::read(&path).expect("the stored file"), [7; 8]);
        // A deadline already passed stops a transfer that still has
        // bytes - but an empty body completes: there is no read left to
        // run out of time.
        let passed = Instant::now();
        assert!(matches!(
            copy(&mut std::io::repeat(0).take(9), None, passed, 100),
            Err(UpstreamFetchError::TimedOut { .. })
        ));
        copy(&mut std::io::empty(), None, passed, 8).expect("an empty body");
    }
}
