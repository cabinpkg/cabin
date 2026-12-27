//! Bind the protected source files to whole-crate Verus results. The
//! comparison only looks backwards at modules already protected on the base.
//! Such a module may move with its file name to a place of its own, in any
//! crate, if it is protected there and keeps its functions.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use anyhow::{Context as _, Result, ensure};
use serde_json::Value;

use crate::{coverage, items};

const MANIFEST: &str = "crates/xtask-verify/Cargo.toml";

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()?;
    ensure!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

pub fn base(root: &Path) -> Result<Option<String>> {
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        let base = std::env::var("VERUS_BASE").context("missing event base for verification")?;
        let head = std::env::var("GITHUB_SHA")?;
        return event_base(root, base, &head).map(Some);
    }
    let base = local_base(root);
    if base.is_none() {
        eprintln!(
            "warning: no merge base with origin/main or main; checking current contracts without history"
        );
    }
    Ok(base)
}

// Match cargo ci's local fallback, including a checkout without a remote.
fn local_base(root: &Path) -> Option<String> {
    ["origin/main", "main"].iter().find_map(|reference| {
        git(root, &["merge-base", "HEAD", reference])
            .ok()
            .map(|sha| sha.trim().to_owned())
    })
}

fn event_base(root: &Path, base: String, head: &str) -> Result<String> {
    ensure!(
        base.len() == 40 && base.bytes().all(|b| b.is_ascii_hexdigit()) && base != head,
        "expected an event base distinct from the checked commit"
    );
    ensure!(
        git(root, &["rev-parse", "HEAD"])?.trim() == head,
        "verification checkout differs from GITHUB_SHA"
    );
    git(root, &["merge-base", "--is-ancestor", &base, "HEAD"])
        .context("event base missing from checkout history")?;
    Ok(base)
}

fn modules(manifest: &str) -> Result<Vec<String>> {
    let doc: toml::Table = toml::from_str(manifest)?;
    let list = doc["package"]
        .get("metadata")
        .and_then(|m| m.get("guarded-modules"));
    Ok(list
        .cloned()
        .map(toml::Value::try_into)
        .transpose()?
        .unwrap_or_default())
}

fn require(required: &[String], present: &[String], problem: &str) -> Result<()> {
    if let Some(name) = coverage::missing(required, present) {
        anyhow::bail!("{problem}: `{name}`");
    }
    Ok(())
}

fn distinct(names: &[String], problem: &str) -> Result<()> {
    if let Some(name) = coverage::repeated(names) {
        anyhow::bail!("{problem}: `{name}`");
    }
    Ok(())
}

fn rust_path(name: &str) -> String {
    name.replace('-', "_").replace('/', "::")
}

fn source(name: &str) -> String {
    format!("crates/{}.rs", name.replacen('/', "/src/", 1))
}

// Cargo selects the actual root. A stale src/lib.rs may still exist when
// a manifest changes the target path.
fn crate_root<'a>(metadata: &'a Value, dir: &str) -> Result<&'a Path> {
    let workspace = Path::new(
        metadata["workspace_root"]
            .as_str()
            .context("missing workspace root")?,
    );
    let manifest = workspace.join("crates").join(dir).join("Cargo.toml");
    let package = metadata["packages"]
        .as_array()
        .context("missing packages")?
        .iter()
        .find(|p| {
            p["manifest_path"]
                .as_str()
                .is_some_and(|path| Path::new(path) == manifest)
        })
        .with_context(|| format!("missing guarded crate `{dir}`"))?;
    ensure!(
        package["metadata"]["verus"]["verify"] == true,
        "guarded crate `{dir}` must opt into verification"
    );
    let name = dir.replace('-', "_");
    let targets = package["targets"].as_array().context("missing targets")?;
    let target = targets
        .iter()
        .find(|t| t["name"] == name && t["kind"][0] == "lib")
        .or_else(|| {
            targets
                .iter()
                .find(|t| t["name"] == dir && t["kind"][0] == "bin")
        })
        .with_context(|| format!("missing target for guarded crate `{dir}`"))?;
    let file = Path::new(
        target["src_path"]
            .as_str()
            .context("missing target source")?,
    );
    let src = workspace.join("crates").join(dir).join("src");
    ensure!(
        file == src.join("lib.rs") || file == src.join("main.rs"),
        "unsupported guarded root {}",
        file.display()
    );
    Ok(file)
}

pub fn required(root: &Path, metadata: &Value, base: Option<&str>) -> Result<Vec<String>> {
    let guarded = modules(&fs::read_to_string(root.join(MANIFEST))?)?;
    ensure!(!guarded.is_empty(), "no guarded verification modules");
    distinct(&guarded, "module guarded twice")?;
    let mut required = Vec::new();
    for name in &guarded {
        let (dir, path) = name.split_once('/').context("expected crate/module")?;
        let mut file = crate_root(metadata, dir)?.to_path_buf();
        let mut parent = file.parent().unwrap().to_path_buf();
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            items::declaration(&fs::read_to_string(&file)?, part, parts.peek().is_none())
                .with_context(|| format!("check `{name}` in {}", file.display()))?;
            parent.push(part);
            file = parent.with_extension("rs");
            if parts.peek().is_some() && !file.is_file() {
                file = parent.join("mod.rs");
            }
        }
        let source = fs::read_to_string(&file)
            .with_context(|| format!("expected guarded leaf {}", file.display()))?;
        let current = items::functions(&rust_path(name), &source)
            .with_context(|| format!("check {}", file.display()))?;
        required.extend(current);
    }
    if let Some(base) = base {
        let blob = |path: &str| git(root, &["cat-file", "blob", &format!("{base}:{path}")]);
        let previous = modules(&blob(MANIFEST)?)?;
        let unmoved = previous
            .iter()
            .filter(|name| root.join(source(name)).exists())
            .cloned()
            .collect::<Vec<_>>();
        require(&unmoved, &guarded, "removed verification guard")?;
        // The file name only finds a place to propose. Modules with the same
        // file name take the new places in the order listed. `coverage`
        // decides, for any proposal, that every module has a guarded place of
        // its own.
        let mut places = Vec::<String>::new();
        for name in &previous {
            let file = Path::new(name).file_name();
            let found = guarded
                .iter()
                .find(|new| {
                    !previous.contains(new)
                        && !places.contains(new)
                        && Path::new(new).file_name() == file
                })
                .filter(|_| !guarded.contains(name));
            places.push(found.unwrap_or(name).clone());
        }
        require(&places, &guarded, "removed verification guard")?;
        distinct(&places, "two guarded modules moved to one place")?;
        for (name, place) in previous.iter().zip(&places) {
            require(
                &items::functions(&rust_path(place), &blob(&source(name))?)?,
                &required,
                "lost guarded function",
            )?;
        }
    }
    Ok(required)
}

/// The report of every checked crate, from cargo-verus's stdout.
///
/// # Errors
///
/// A stdout without a report, or one that is not valid JSON.
pub fn reports(stdout: &[u8]) -> Result<Vec<Value>> {
    // cargo-verus forwards the JSON flags only to roots. vstd can print
    // its ordinary summary before the stream of root reports.
    let start = stdout
        .iter()
        .position(|b| *b == b'{')
        .context("no Verus JSON report")?;
    serde_json::Deserializer::from_slice(&stdout[start..])
        .into_iter()
        .collect::<Result<_, _>>()
        .context("invalid Verus JSON report")
}

/// Demand a verified production function from each of `crates`, and every
/// `required` one.
pub fn check(crates: &[String], required: &[String], output: &Output) -> Result<()> {
    ensure!(
        output.status.success(),
        "cargo-verus failed with {}",
        output.status
    );
    let mut checked = Vec::new();
    for report in reports(&output.stdout)? {
        let result = &report["verification-results"];
        ensure!(
            result["success"] == true && result["is-verifying-entire-crate"] == true,
            "Verus did not successfully verify the whole crate"
        );
        let modules = &report["times-ms"]["smt"]["smt-run-module-times"];
        for module in modules.as_array().context("no Verus module results")? {
            for item in module["function-breakdown"]
                .as_array()
                .context("no Verus function results")?
            {
                coverage::record(
                    &mut checked,
                    item["function"]
                        .as_str()
                        .context("missing Verus function name")?
                        .to_owned(),
                    item["mode:"]
                        .as_str()
                        .context("missing Verus function mode")?,
                    item["success"] == true,
                );
            }
        }
    }
    // A report names its crate only in the paths of its functions.
    let reported = checked
        .iter()
        .filter_map(|function| Some(function.split_once("::")?.0.to_owned()))
        .collect::<Vec<_>>();
    require(
        crates,
        &reported,
        "Verus reported no production function of the crate",
    )?;
    require(
        required,
        &checked,
        "Verus did not verify the production function",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::prelude::*;

    // Isolate the fixture from the caller's Git hooks, identity and signing.
    fn fixture(root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_TEMPLATE_DIR")
            .env_remove("GIT_CONFIG_COUNT")
            .env("GIT_CONFIG_GLOBAL", root.join("absent"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "cabin test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "cabin test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn metadata(root: &Path) -> Value {
        serde_json::json!({
            "workspace_root": root,
            "packages": [{
                "manifest_path": root.join("crates/a/Cargo.toml"),
                "targets": [{"name":"a", "kind":["lib"], "src_path":root.join("crates/a/src/lib.rs")}],
                "metadata": {"verus": {"verify": true}}
            }]
        })
    }

    #[test]
    fn a_guarded_module_may_move_to_a_place_of_its_own() {
        let root = assert_fs::TempDir::new().unwrap();
        let write = |path: &str, text: &str| root.child(path).write_str(text).unwrap();
        let guard = |list: &str| {
            write(
                MANIFEST,
                &format!("[package.metadata]\nguarded-modules = [{list}]"),
            );
        };
        let remove = |path: &str| fs::remove_file(root.join(path)).unwrap();
        let one = "verus! { fn one() -> u8 returns 1 { 1 } }";
        let both = format!("{one}verus! {{ fn two() -> u8 returns 2 {{ 2 }} }}");
        write("crates/a/src/lib.rs", "mod x; mod y; mod z;");
        for module in ["x", "y", "z"] {
            write(
                &format!("crates/a/src/{module}.rs"),
                "#[verus_verify] mod leaf; #[verus_verify] mod other;",
            );
            write(&format!("crates/a/src/{module}/leaf.rs"), &both);
            write(&format!("crates/a/src/{module}/other.rs"), &both);
        }
        guard("'a/x/leaf', 'a/y/leaf'");
        fixture(&root, &["init", "-q", "-b", "main", "."]);
        fixture(&root, &["add", "."]);
        fixture(&root, &["commit", "-qm", "test: guard two modules"]);
        let base = fixture(&root, &["rev-parse", "HEAD"]);
        let check =
            || required(&root, &metadata(&root), Some(&base)).map_err(|error| error.to_string());

        for names in [
            "'a/x/leaf', 'a/y/leaf', 'a/x/leaf'",
            "'a/y/leaf', 'a/x/leaf', 'a/z/leaf', 'a/x/leaf', 'a/z/other'",
        ] {
            guard(names);
            assert!(check().unwrap_err().contains("twice: `a/x/leaf`"));
        }
        // A copy, a removal, a move, a move that loses a function, two modules
        // in one place, and two that move at once.
        guard("'a/y/leaf', 'a/z/leaf'");
        assert!(check().unwrap_err().contains("guard: `a/x/leaf`"));
        remove("crates/a/src/x/leaf.rs");
        guard("'a/y/leaf', 'a/z/other'");
        assert!(check().unwrap_err().contains("guard: `a/x/leaf`"));
        guard("'a/y/leaf', 'a/z/leaf'");
        assert_eq!(
            check().unwrap()[2..],
            ["a::z::leaf::one", "a::z::leaf::two"]
        );
        write("crates/a/src/z/leaf.rs", one);
        assert!(check().unwrap_err().contains("function: `a::z::leaf::two`"));
        write("crates/a/src/z/leaf.rs", &both);
        remove("crates/a/src/y/leaf.rs");
        guard("'a/z/leaf'");
        assert!(check().unwrap_err().contains("guard: `a/y/leaf`"));
        write("crates/a/src/lib.rs", "mod w; mod x; mod y; mod z;");
        write("crates/a/src/w.rs", "#[verus_verify] mod leaf;");
        write("crates/a/src/w/leaf.rs", &both);
        guard("'a/z/leaf', 'a/w/leaf'");
        assert_eq!(check().unwrap().len(), 4);
        // A listed module answers for itself, whatever a new one beside it has.
        write("crates/a/src/x/leaf.rs", one);
        write("crates/a/src/y/leaf.rs", &both);
        guard("'a/x/leaf', 'a/y/leaf', 'a/z/leaf'");
        assert!(check().unwrap_err().contains("function: `a::x::leaf::two`"));
    }

    #[test]
    fn checked_tree_is_compared_with_the_event_base_even_after_an_intermediate_commit() {
        let root = assert_fs::TempDir::new().unwrap();
        let fixture = |args: &[&str]| fixture(&root, args);
        fixture(&["init", "-q", "-b", "main", "."]);
        assert!(local_base(&root).is_none());
        root.child(MANIFEST)
            .write_str(
                r"[package.metadata]
guarded-modules = ['a/leaf']",
            )
            .unwrap();
        root.child("crates/a/src/lib.rs")
            .write_str("#[verus_verify] mod leaf;")
            .unwrap();
        let leaf = root.child("crates/a/src/leaf.rs");
        let one = "verus! { fn one() -> u8 returns 1 { 1 } }";
        let two = "verus! { fn two() -> u8 returns 2 { 2 } }";
        leaf.write_str(&format!("{one}{two}")).unwrap();
        fixture(&["add", "."]);
        fixture(&["commit", "-qm", "test: guard both functions"]);
        let base = fixture(&["rev-parse", "HEAD"]);
        fixture(&["checkout", "-qb", "topic"]);
        leaf.write_str(one).unwrap();
        fixture(&["commit", "-qam", "test: drop the second function"]);
        fixture(&[
            "commit",
            "--allow-empty",
            "-qm",
            "test: advance the checked head",
        ]);
        let head = fixture(&["rev-parse", "HEAD"]);
        assert_eq!(local_base(&root).unwrap(), base);
        assert!(event_base(&root, head.clone(), &head).is_err());
        assert!(event_base(&root, base.clone(), &base).is_err());
        assert!(event_base(&root, "1".repeat(40), &head).is_err());
        let base = event_base(&root, base, &head).unwrap();
        let base = Some(base.as_str());
        let metadata = metadata(&root);
        assert_eq!(required(&root, &metadata, None).unwrap(), ["a::leaf::one"]);
        let err = required(&root, &metadata, base).unwrap_err();
        assert!(err.to_string().contains("a::leaf::two"), "{err}");
        leaf.write_str(&format!("{one}{two}")).unwrap();
        assert_eq!(
            required(&root, &metadata, base).unwrap(),
            ["a::leaf::one", "a::leaf::two"]
        );
        root.child("crates/a/src/lib.rs")
            .write_str("#[verus_verify] mod leaf; #[verus_verify] mod another;")
            .unwrap();
        root.child("crates/a/src/another.rs")
            .write_str(one)
            .unwrap();
        let manifest = root.child(MANIFEST);
        manifest
            .write_str("[package.metadata]\nguarded-modules = ['a/leaf', 'a/another']")
            .unwrap();
        assert!(required(&root, &metadata, base).is_ok());
        manifest
            .write_str("[package.metadata]\nguarded-modules = ['a/another']")
            .unwrap();
        assert!(
            required(&root, &metadata, base)
                .unwrap_err()
                .to_string()
                .contains("removed verification guard")
        );
        manifest
            .write_str("[package.metadata]\nguarded-modules = ['a/leaf']")
            .unwrap();
        root.child("crates/a/src/leaf/mod.rs")
            .write_str(&format!("{one}{two}"))
            .unwrap();
        fs::remove_file(&leaf).unwrap();
        assert!(required(&root, &metadata, base).is_err());
    }

    #[test]
    fn guarded_target_must_opt_in_and_use_the_checked_root() {
        let mut metadata = serde_json::json!({
            "workspace_root": "workspace",
            "packages": [{
                "manifest_path": "workspace/crates/a/Cargo.toml",
                "metadata": {"verus": {"verify": true}},
                "targets": [{"name":"a", "kind":["lib"], "src_path":"workspace/crates/a/src/lib.rs"}]
            }]
        });
        assert!(crate_root(&metadata, "a").is_ok());
        let mut moved = metadata.clone();
        moved["packages"][0]["targets"][0]["src_path"] = "workspace/crates/a/src/other.rs".into();
        assert!(crate_root(&moved, "a").is_err());
        metadata["packages"][0]["metadata"] = Value::Null;
        assert!(crate_root(&metadata, "a").is_err());
    }

    #[test]
    fn extra_proofs_do_not_replace_a_guarded_body() {
        let mut report = serde_json::json!({
            "verification-results": {"success":true, "is-verifying-entire-crate":true},
            "times-ms":{"smt":{"smt-run-module-times":[{"function-breakdown":[
                {"function":"a::decision", "mode:":"exec", "success":true},
                {"function":"a::helper", "mode:":"exec", "success":false},
                {"function":"a::helper", "mode:":"proof", "success":true}
            ]}]}}
        });
        let crates = ["a".to_owned()];
        let names = ["a::decision".to_owned(), "a::helper".to_owned()];
        let mut output = Command::new("git")
            .arg("--invalid-option")
            .output()
            .unwrap();
        output.stdout = serde_json::to_vec(&report).unwrap();
        assert!(check(&crates, &names[..1], &output).is_err());
        output.status = std::process::ExitStatus::default();
        check(&crates, &names[..1], &output).unwrap();
        assert!(check(&crates, &names, &output).is_err());
        report["verification-results"]["is-verifying-entire-crate"] = false.into();
        output.stdout = serde_json::to_vec(&report).unwrap();
        assert!(check(&crates, &names[..1], &output).is_err());
        output.stdout.clear();
        assert!(check(&crates, &names, &output).is_err());
    }

    #[test]
    fn each_crate_needs_its_own_report() {
        let report = |function: &str| {
            serde_json::json!({
                "verification-results": {"success":true, "is-verifying-entire-crate":true},
                "times-ms":{"smt":{"smt-run-module-times":[{"function-breakdown":[
                    {"function":function, "mode:":"exec", "success":true}
                ]}]}}
            })
        };
        let crates = ["guarded".to_owned(), "not_guarded".to_owned()];
        let required = ["guarded::decision".to_owned()];
        let mut output = Output {
            status: std::process::ExitStatus::default(),
            stdout: report("guarded::decision").to_string().into_bytes(),
            stderr: Vec::new(),
        };
        let error = check(&crates, &required, &output).unwrap_err();
        assert!(error.to_string().contains("`not_guarded`"), "{error}");
        output
            .stdout
            .extend(report("not_guarded::helper").to_string().bytes());
        check(&crates, &required, &output).unwrap();

        // Even after all required bodies have been reported, the rest
        // of the stream must be complete and successful.
        let valid = output.stdout.len();
        for field in ["success", "is-verifying-entire-crate"] {
            let mut extra = report("extra::helper");
            extra["verification-results"][field] = false.into();
            output.stdout.extend(extra.to_string().bytes());
            let error = check(&crates, &required, &output).unwrap_err();
            assert!(
                error.to_string().contains("whole crate"),
                "{field}: {error}"
            );
            output.stdout.truncate(valid);
        }
        output.stdout.push(b'{');
        let error = check(&crates, &required, &output).unwrap_err();
        assert!(
            error.to_string().contains("invalid Verus JSON report"),
            "{error}"
        );
    }
}
