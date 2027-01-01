//! `cabin search` against a loopback registry with fixed replies; the
//! registry's own tests cover what matches.

use super::loopback::{Loopback, Request, registry_config, reply};
use super::standard_compat::flat_contains;
use super::*;

const FOUND: &str = r#"{"schema":1,"total":5,"packages":[
    {"name":"example/mathlib","version":"1.0.0","description":"Vectors – gerade Größen"},
    {"name":"zeta/mathlib","version":"3.0.0","description":"Other\u001b[31m vectors"},
    {"name":"example/mathlib-extra","version":"1.0.0-alpha.10"}]}"#;

/// A registry below a path, which answers the search route with one
/// reply, and everything but `config.json` with 404.
struct Registry {
    server: Loopback,
    url: String,
}

impl Registry {
    /// `fields` is what `config.json` says beyond the required fields,
    /// given the server's URL.
    fn start(
        fields: impl Fn(&str) -> serde_json::Value + Send + 'static,
        status: u16,
        body: impl Into<String>,
    ) -> Self {
        let body = body.into();
        let server =
            Loopback::start(
                move |url, request| match request.path.split('?').next().unwrap() {
                    "/base/config.json" => registry_config(&fields(&format!("{url}/base"))),
                    "/base/api/v1/packages" => reply(status, body.as_str()),
                    _ => reply(404, ""),
                },
            );
        let url = format!("{}/base", server.url);
        Self { server, url }
    }

    /// The index and the API on one origin.
    fn answering(status: u16, reply: impl Into<String>) -> Self {
        Self::start(|url| serde_json::json!({ "api": url }), status, reply)
    }

    /// Runs beside a broken manifest, which a command that is given its
    /// registry does not read.
    fn search(&self, args: &[&str]) -> assert_cmd::assert::Assert {
        let cwd = TempDir::new().unwrap();
        cwd.child("cabin.toml").write_str("[").unwrap();
        cabin()
            .current_dir(cwd.path())
            .arg("search")
            .args(args)
            .args(["--index-url", &self.url])
            .assert()
    }

    fn requests(&self) -> Vec<String> {
        let requests = self.server.requests();
        requests.iter().map(Request::line).collect()
    }
}

#[test]
fn search_lists_packages_as_dependency_lines() {
    let registry = Registry::answering(200, FOUND);
    registry
        .search(&["Größe", "&limit=9", "--limit", "3"])
        .success()
        .stdout(
            r#""example/mathlib" = "1.0.0"                   # Vectors – gerade Größen
"zeta/mathlib" = "3.0.0"                      # Other\u{1b}[31m vectors
"example/mathlib-extra" = "1.0.0-alpha.10"
"#,
        )
        .stderr(predicate::str::contains("3 of 5 matching packages listed"));
    assert_eq!(
        registry.requests(),
        [
            "/base/config.json",
            "/base/api/v1/packages?q=Gr%C3%B6%C3%9Fe+%26limit%3D9&limit=3",
        ]
    );
}

#[test]
fn search_without_a_match_succeeds_and_says_so_on_stderr() {
    Registry::answering(200, r#"{"schema":1,"total":0,"packages":[]}"#)
        .search(&["mathlib"])
        .success()
        .stdout("")
        .stderr(predicate::str::contains("no package matches"));
}

/// The hosted registry has its index and its API on two origins.  The
/// token is the one for the index's origin, but only the API gets it,
/// also when the index does not ask for a token.
#[test]
fn search_sends_the_index_token_to_the_api_origin_only() {
    for (auth_required, token, status, expected) in [
        (true, Some("cabin_ses_test"), 200, ""),
        (false, Some("cabin_ses_test"), 200, ""),
        (false, None, 200, ""),
        (false, Some("cabin_ses_test"), 403, "private alpha"),
        (false, Some("cabin_ses_test"), 401, "rejected the token"),
        (true, Some("cabin_ses_test"), 401, "rejected the token"),
        (true, None, 401, "to store a token"),
    ] {
        let api = Registry::answering(
            status,
            if status == 403 {
                r#"{"errors":[{"detail":"no","code":"registry_private_alpha"}]}"#
            } else {
                FOUND
            },
        );
        let fields = serde_json::json!({ "api": api.url, "auth-required": auth_required });
        let index = Registry::start(move |_| fields.clone(), 404, "");
        let cwd = TempDir::new().unwrap();
        let mut command = cabin();
        command
            .current_dir(cwd.path())
            .args(["search", "mathlib", "--index-url", &index.url]);
        if let Some(token) = token {
            command.env("CABIN_REGISTRY_TOKEN", token);
        }
        if status == 200 {
            command
                .assert()
                .success()
                .stdout(predicate::str::contains("example/mathlib"));
        } else if status == 403 {
            let assertion = command.assert().failure();
            let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
            assert!(flat_contains(&stderr, expected), "{stderr}");
            assert!(
                flat_contains(&stderr, "for a public read, retry without credentials"),
                "{stderr}"
            );
            assert!(!stderr.contains("cabin login"), "{stderr}");
        } else {
            let advice = format!("cabin login --index-url {}/`", index.url);
            command
                .assert()
                .failure()
                .stderr(predicate::str::contains(expected).and(predicate::str::contains(advice)));
        }
        assert_eq!(index.requests(), ["/base/config.json"]);
        let credential = token.map_or(String::new(), |token| format!(" Bearer {token}"));
        assert_eq!(
            api.requests(),
            [format!(
                "/base/api/v1/packages?q=mathlib&limit=10{credential}"
            )]
        );
    }
}

/// A stored session is good for the API it was made for, whatever
/// `config.json` names since.
#[test]
fn search_sends_a_session_only_to_the_api_it_was_made_for() {
    let api = Registry::answering(200, FOUND);
    let fields = serde_json::json!({ "api": api.url });
    let index = Registry::start(move |_| fields.clone(), 404, "");
    let origin = index.url.strip_suffix("/base").unwrap();
    let home = TempDir::new().unwrap();
    let search = |minted_for: &str| {
        home.child("credentials.toml")
            .write_str(&format!(
                r#"[registries."{origin}"]
token = "cabin_ses_test"
expires-at = "2999-01-01T00:00:00.000Z"
api-url = "{minted_for}"
"#
            ))
            .unwrap();
        cabin()
            .current_dir(home.path())
            .env("CABIN_CONFIG_HOME", home.path())
            .args(["search", "mathlib", "--index-url", &index.url])
            .assert()
    };
    search(r"http://127.0.0.1:1/\u001b")
        .failure()
        .stderr(predicate::str::contains("made for `http://127.0.0.1:1`"))
        .stderr(predicate::str::contains("its token was not sent"));
    assert_eq!(api.requests(), Vec::<String>::new());

    // The origin decides: the API's path may change.
    search(api.url.strip_suffix("/base").unwrap()).success();
    assert_eq!(
        api.requests(),
        ["/base/api/v1/packages?q=mathlib&limit=10 Bearer cabin_ses_test"]
    );
}

/// `CABIN_REGISTRY_TOKEN` names no registry, so one that a
/// `[source-replacement]` chose does not get it.  An explicit
/// `--index-url` is not replaced.
#[test]
fn search_replaces_only_a_configured_registry_and_withholds_the_env_token() {
    let registry = Registry::answering(200, FOUND);
    let replaced = Registry::answering(200, FOUND);
    let home = TempDir::new().unwrap();
    home.child("config.toml")
        .write_str(&format!(
            r#"[registry]
index-url = "{}"

[source-replacement]
"{}" = {{ index-url = "{}" }}
"#,
            replaced.url, replaced.url, registry.url
        ))
        .unwrap();
    let search = |args: &[&str]| {
        cabin()
            .current_dir(home.path())
            .env_remove("CABIN_NO_CONFIG")
            .env("CABIN_CONFIG_HOME", home.path())
            .env("CABIN_REGISTRY_TOKEN", "cabin_ses_test")
            .args(["search", "mathlib", "--limit", "1"])
            .args(args)
            .assert()
            .success()
            // The registry sends more than asked for.
            .stdout("\"example/mathlib\" = \"1.0.0\"    # Vectors – gerade Größen\n");
    };
    let route = "/base/api/v1/packages?q=mathlib&limit=1";
    search(&[]);
    assert_eq!(registry.requests(), ["/base/config.json", route]);
    assert_eq!(replaced.requests(), Vec::<String>::new());

    search(&["--index-url", &replaced.url]);
    assert_eq!(
        replaced.requests(),
        [
            "/base/config.json".to_owned(),
            format!("{route} Bearer cabin_ses_test")
        ]
    );
    assert_eq!(registry.requests().len(), 2);
}

/// A trusted project may name a loopback index, whose `config.json` must not
/// choose where a token goes.
#[test]
fn search_sends_no_token_from_a_loopback_index_to_a_remote_api() {
    let index = Registry::start(
        |_| serde_json::json!({ "api": "https://registry.example.com" }),
        404,
        "",
    );
    let cwd = TempDir::new().unwrap();
    cabin()
        .current_dir(cwd.path())
        .env("CABIN_REGISTRY_TOKEN", "cabin_ses_test")
        .args(["search", "mathlib", "--index-url", &index.url])
        .assert()
        .failure()
        .stderr(predicate::str::contains("must not receive a credential"));
    assert_eq!(index.requests(), ["/base/config.json"]);
}

#[test]
fn search_names_a_registry_without_the_route() {
    for registry in [
        Registry::start(|_| serde_json::json!({}), 200, FOUND),
        Registry::answering(404, ""),
    ] {
        registry
            .search(&["mathlib"])
            .failure()
            .stderr(predicate::str::contains("has no search"));
    }
}

#[test]
fn search_reports_refusals_and_bad_replies() {
    let coded = |code: &str| format!(r#"{{"errors":[{{"detail":"no","code":"{code}"}}]}}"#);
    let hit = |name: &str| {
        format!(r#"{{"schema":1,"total":1,"packages":[{{"name":"{name}","version":"1.0.0"}}]}}"#)
    };
    for (status, reply, expected) in [
        (401, coded("registry_private_alpha"), "private alpha"),
        (503, coded("registry_over_budget"), "infrastructure budget"),
        (
            503,
            r#"{"errors":[{"detail":"no catalog"}]}"#.to_owned(),
            "cannot search its packages right now",
        ),
        (500, String::new(), "server returned 500"),
        (200, "<html>".to_owned(), "a reply Cabin cannot read"),
        (200, hit("../x"), "a reply Cabin cannot read"),
    ] {
        Registry::answering(status, reply)
            .search(&["mathlib", "--limit", "2"])
            .failure()
            .stderr(predicate::str::contains(expected));
    }
}

/// The registry chooses the names, and the grammar bounds no length.
#[test]
fn search_lists_a_name_of_any_length() {
    let name = "a".repeat(70_000);
    let reply = format!(
        r#"{{"schema":1,"total":1,"packages":[{{"name":"{name}","version":"1.0.0","description":"Long"}}]}}"#
    );
    Registry::answering(200, reply)
        .search(&[&"ü".repeat(64)])
        .success()
        .stdout(format!("\"{name}\" = \"1.0.0\"    # Long\n"));
}

#[test]
fn search_asks_no_registry_for_a_bad_request_offline_or_with_a_local_index() {
    let registry = Registry::answering(200, FOUND);
    let long = "x".repeat(65);
    for (args, reason) in [
        (&[" "][..], "must have 1 to 64 characters"),
        (&[&long], "must have 1 to 64 characters"),
        (&["x", "--limit", "0"], "0 is not in 1..=100"),
        (&["x", "--limit", "101"], "101 is not in 1..=100"),
    ] {
        registry
            .search(args)
            .failure()
            .stderr(predicate::str::contains(reason));
    }

    let cwd = TempDir::new().unwrap();
    cwd.child("cabin.toml")
        .write_str("[package]\nname = \"app\"\nversion = \"0.1.0\"\n")
        .unwrap();
    cwd.child(".cabin/registry").create_dir_all().unwrap();
    for (registry_config, offline, expected) in [
        (
            format!("index-url = \"{}\"", registry.url),
            "1",
            "CABIN_NET_OFFLINE",
        ),
        (
            "index-path = \"registry\"".to_owned(),
            "0",
            "is a local directory",
        ),
    ] {
        cwd.child(".cabin/config.toml")
            .write_str(&format!("[registry]\n{registry_config}\n"))
            .unwrap();
        cabin()
            .current_dir(cwd.path())
            .env_remove("CABIN_NO_CONFIG")
            .env("CABIN_NET_OFFLINE", offline)
            .args(["search", "mathlib"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(expected));
    }
    assert_eq!(registry.requests(), Vec::<String>::new());
}
