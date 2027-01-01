//! HTTP servers on loopback that stand in for a registry, for GitHub, or
//! for the token service of GitHub Actions.

use std::io::{Cursor, ErrorKind};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub(crate) type Reply = tiny_http::Response<Cursor<Vec<u8>>>;

pub(crate) fn reply(status: u16, body: impl Into<String>) -> Reply {
    tiny_http::Response::from_string(body).with_status_code(status)
}

/// An answer that names no content type.
pub(crate) fn untyped(status: u16, body: impl Into<Vec<u8>>) -> Reply {
    tiny_http::Response::from_data(body).with_status_code(status)
}

/// The refusal of a request without the credential that a registry asks for.
pub(crate) fn unauthorized() -> Reply {
    reply(401, r#"{"errors":[{"detail":"authentication required"}]}"#)
}

/// The `config.json` of a registry: the fields that every one has, and
/// `more`.
pub(crate) fn registry_config(more: &serde_json::Value) -> Reply {
    let mut config = serde_json::json!({
        "schema": 2, "kind": "file-registry", "packages": "packages", "archives": "archives",
    });
    for (key, value) in more.as_object().unwrap() {
        config[key] = value.clone();
    }
    reply(200, config.to_string())
}

/// The file below `root` that `path` names.
pub(crate) fn file(root: &Path, path: &str) -> Reply {
    if path.contains("..") {
        return untyped(400, "");
    }
    let path = root.join(path.trim_start_matches('/'));
    if !path.is_file() {
        return untyped(404, "");
    }
    match std::fs::read(path) {
        Ok(bytes) => untyped(200, bytes),
        Err(_) => untyped(500, ""),
    }
}

#[derive(Clone)]
pub(crate) struct Request {
    pub(crate) method: String,
    /// With the query.
    pub(crate) path: String,
    /// The first `Authorization` header.
    pub(crate) authorization: Option<String>,
    /// Every `Authorization` header.
    credentials: Vec<String>,
    /// The `Cabin-Upload-Id` header.
    pub(crate) upload_id: Option<String>,
    pub(crate) body: Vec<u8>,
}

impl Request {
    fn read(request: &mut tiny_http::Request) -> Self {
        let mut body = Vec::new();
        let _ = request.as_reader().read_to_end(&mut body);
        let headers = |name: &'static str| {
            let found = request.headers().iter().filter(|h| h.field.equiv(name));
            found.map(|h| h.value.to_string()).collect::<Vec<_>>()
        };
        let credentials = headers("Authorization");
        Self {
            method: request.method().as_str().to_owned(),
            path: request.url().to_owned(),
            authorization: credentials.first().cloned(),
            credentials,
            upload_id: headers("Cabin-Upload-Id").into_iter().next(),
            body,
        }
    }

    /// Whether an `Authorization` header carries `token`.
    pub(crate) fn bears(&self, token: &str) -> bool {
        self.credentials.contains(&format!("Bearer {token}"))
    }

    /// The path, then the credential.
    pub(crate) fn line(&self) -> String {
        match &self.authorization {
            Some(credential) => format!("{} {credential}", self.path),
            None => self.path.clone(),
        }
    }
}

/// A server on a port of its own, which runs until it is dropped.
pub(crate) struct Loopback {
    server: Arc<tiny_http::Server>,
    thread: Option<JoinHandle<()>>,
    pub(crate) url: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl Loopback {
    /// Answers each request with what `answer` makes of the server's URL
    /// and the request.
    pub(crate) fn start(answer: impl FnMut(&str, &Request) -> Reply + Send + 'static) -> Self {
        Self::keeping(|_| true, answer)
    }

    /// [`Self::start`], keeping only the requests that `kept` names.
    pub(crate) fn keeping(
        kept: impl Fn(&Request) -> bool + Send + 'static,
        mut answer: impl FnMut(&str, &Request) -> Reply + Send + 'static,
    ) -> Self {
        let server =
            Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind tiny_http on loopback"));
        let addr = server.server_addr().to_ip().expect("loopback addr");
        let url = format!("http://{addr}");
        let requests = Arc::<Mutex<Vec<Request>>>::default();
        let (listener, log, own_url) = (Arc::clone(&server), Arc::clone(&requests), url.clone());
        let thread = std::thread::spawn(move || {
            while let Ok(mut incoming) = listener.recv() {
                let request = Request::read(&mut incoming);
                let reply = answer(&own_url, &request);
                // Before the reply, after which the command may be done.
                if kept(&request) {
                    log.lock().unwrap().push(request);
                }
                let _ = incoming.respond(reply);
            }
        });
        Self {
            server,
            thread: Some(thread),
            url,
            requests,
        }
    }

    /// Every request kept so far, in order.
    pub(crate) fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    /// Every request kept until the server has stopped, those that came
    /// after the command ended included.
    pub(crate) fn finish(mut self) -> Vec<Request> {
        self.server.unblock();
        self.thread.take().unwrap().join().unwrap();
        self.take()
    }

    /// The requests kept since the last call, in order.
    pub(crate) fn take(&self) -> Vec<Request> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A port that answers nothing and notices a connection, even one without
/// a request.
pub(crate) struct Untouched {
    listener: TcpListener,
    pub(crate) url: String,
}

impl Untouched {
    pub(crate) fn bind() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        Self { listener, url }
    }

    /// Fails with `why` if something has connected.
    pub(crate) fn assert_untouched(&self, why: &str) {
        match self.listener.accept() {
            Err(err) if err.kind() == ErrorKind::WouldBlock => {}
            Ok(_) => panic!("{why}"),
            Err(err) => panic!("unexpected listener state: {err}"),
        }
    }
}
