//! The recipe of a profile-guided build (`cargo perf train`): what the
//! instrumented binary runs, offline and on generated inputs.
//!
//! The scenarios of [`crate::scenario::catalog`] judge such a build, so
//! none of their inputs is used here: projects, workspace and dependency
//! graphs have other sizes, names and sources, and the registry holds
//! other packages. Every command counts, the setup of a scenario included.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use serde_json::json;
use xtask_bench::fixture::{self, FIXTURE_VERSION, Lang, ProjectShape, RegistryFamily};
use xtask_bench::{Expect, Work};

use crate::run;
use crate::scenario::{
    BUILD, CHECK, FETCH, Fixture, Mutation, RESOLVE, RESOLVE_HTTP, RESOLVE_LOCKED, Scenario, TEST,
    archives, unlock,
};

/// Bumped with every change to the recipe or its inputs.
pub const VERSION: u32 = 1;

const C: ProjectShape = ProjectShape {
    name: "drill",
    lang: Lang::C,
    sources: 9,
    tests: 4,
};
const CXX: ProjectShape = ProjectShape {
    name: "drill",
    lang: Lang::Cxx,
    sources: 31,
    tests: 6,
};
const MEMBERS: usize = 27;
/// Plans a dependency's objects, and builds none: a library needs only
/// its headers.
const SELECTED: &[&str] = &["build", "-p", "t001", "--no-compiler-wrapper"];

const WIDE: RegistryFamily = RegistryFamily {
    prefix: "tw",
    packages: 48,
    versions: 6,
    fanout: 4,
    unsatisfiable_newest: true,
    optional_chain: false,
    payload_files: 0,
};
const DEEP: RegistryFamily = RegistryFamily {
    prefix: "td",
    packages: 70,
    versions: 2,
    fanout: 2,
    unsatisfiable_newest: false,
    optional_chain: false,
    payload_files: 0,
};
const LAZY: RegistryFamily = RegistryFamily {
    prefix: "to",
    packages: 9,
    versions: 1,
    fanout: 1,
    unsatisfiable_newest: false,
    optional_chain: true,
    payload_files: 0,
};
const BLOBS: RegistryFamily = RegistryFamily {
    prefix: "tb",
    packages: 13,
    versions: 1,
    fanout: 0,
    unsatisfiable_newest: false,
    optional_chain: false,
    payload_files: 60,
};
pub const FAMILIES: [RegistryFamily; 4] = [WIDE, DEEP, LAZY, BLOBS];

/// A consumer of the training registry.
///
/// # Errors
/// Returns the first file-system failure.
pub fn write_consumer(dir: &Path, which: &str) -> Result<()> {
    let (family, lang, roots, features): (_, _, usize, &[&str]) = match which {
        "wide" => (WIDE, Lang::C, WIDE.packages, &[]),
        "deep" => (DEEP, Lang::Cxx, 1, &[]),
        "lazy" => (LAZY, Lang::C, 1, &["next"]),
        "blobs" => (BLOBS, Lang::C, BLOBS.packages, &[]),
        other => unreachable!("unknown consumer {other}"),
    };
    let dependencies: Vec<_> = (0..roots)
        .map(|index| (family.name(index), "^1", features))
        .collect();
    fixture::write_consumer(dir, lang, &dependencies)
}

/// The scenarios, and how often each runs after its setup. Warm commands
/// run most, as they do for somebody who works on a project.
#[allow(clippy::too_many_lines)] // one list, an entry per scenario
fn recipe() -> Vec<(Scenario, usize)> {
    let c = Fixture::Project(C);
    let cxx = Fixture::Project(CXX);
    let workspace = Fixture::Workspace("t", MEMBERS);
    let consumer = Fixture::TrainingConsumer;
    let units = |shape: ProjectShape| shape.sources + 1;
    let members = MEMBERS * fixture::MEMBER_SOURCES;
    let unbuilt = || Mutation::Remove("build".to_owned());
    let package = &["package", "--output-dir", "dist"];
    let packaged = |name, project| {
        Scenario::new(name, project, package)
            .prepare(Mutation::Remove("dist".to_owned()))
            .expect(Expect::Entries("dist".to_owned(), 2))
    };
    let locks = |name, which, args, family: RegistryFamily| {
        Scenario::new(name, consumer(which), args)
            .prepare(unlock())
            .expect(Expect::Locks(family.packages))
    };
    vec![
        (Scenario::new("metadata-c", c, &["metadata"]), 10),
        (Scenario::new("metadata-cxx", cxx, &["metadata"]), 10),
        (
            Scenario::new("metadata-workspace", workspace, &["metadata"]),
            10,
        ),
        (Scenario::new("tree-workspace", workspace, &["tree"]), 10),
        (
            Scenario::new("build-c", c, BUILD)
                .prepare(unbuilt())
                .expect(Expect::Compiles(units(C))),
            2,
        ),
        (
            Scenario::new("noop-c", c, BUILD)
                .setup(BUILD)
                .expect(Expect::NoActions),
            10,
        ),
        (
            Scenario::new("noop-cxx", cxx, BUILD)
                .setup(BUILD)
                .expect(Expect::NoActions),
            10,
        ),
        (
            Scenario::new("edit-cxx", cxx, BUILD)
                .setup(BUILD)
                .prepare(Mutation::Touch(CXX.common_header()))
                .expect(Expect::Compiles(CXX.common_includers())),
            3,
        ),
        (
            Scenario::new("check-c", c, CHECK)
                .setup(CHECK)
                .expect(Expect::Work(Work::Checked(units(C)))),
            10,
        ),
        (
            Scenario::new("test-c", c, TEST)
                .setup(TEST)
                .expect(Expect::TestCases("junit.xml".to_owned(), C.tests)),
            3,
        ),
        (
            Scenario::new("noop-workspace", workspace, BUILD)
                .setup(BUILD)
                .expect(Expect::Work(Work::Idle(members))),
            10,
        ),
        (
            Scenario::new("noop-selected", workspace, SELECTED)
                .setup(SELECTED)
                .expect(Expect::NoActions),
            10,
        ),
        (locks("resolve-wide", "wide", RESOLVE, WIDE), 10),
        (locks("resolve-deep", "deep", RESOLVE, DEEP), 10),
        (locks("resolve-lazy", "lazy", RESOLVE, LAZY), 10),
        (locks("resolve-http", "wide", RESOLVE_HTTP, WIDE), 5),
        (
            Scenario::new("resolve-locked", consumer("wide"), RESOLVE_LOCKED)
                .setup(RESOLVE)
                .expect(Expect::Prints(WIDE.packages)),
            10,
        ),
        (
            Scenario::new("fetch-cold", consumer("blobs"), FETCH)
                .prepare(Mutation::Remove("cache".to_owned()))
                .expect(archives(BLOBS.packages)),
            5,
        ),
        (
            Scenario::new("fetch-warm", consumer("blobs"), FETCH)
                .setup(FETCH)
                .expect(archives(BLOBS.packages)),
            10,
        ),
        (packaged("package-c", c), 5),
        (packaged("package-cxx", cxx), 5),
        (
            Scenario::new(
                "vendor",
                consumer("blobs"),
                &[
                    "vendor",
                    "--index-path",
                    "{registry}",
                    "--cache-dir",
                    "cache",
                ],
            )
            .setup(FETCH)
            .prepare(Mutation::Remove("vendor".to_owned()))
            .expect(Expect::Entries(
                "vendor/archives/bench".to_owned(),
                BLOBS.packages,
            )),
            5,
        ),
    ]
}

/// Run the recipe with the instrumented `cabin`. Each scenario's counts
/// go to a directory of its own below `profiles`, and `recipe.json` there
/// says what ran.
///
/// # Errors
/// Returns the first command that failed, did other work than its scenario
/// expects, or wrote no counts.
pub fn run(repo: &Path, cabin: &Path, profiles: &Path) -> Result<()> {
    let profiles = std::path::absolute(profiles)?;
    // The profile runtime adds to the counts that it finds.
    ensure!(!profiles.exists(), "{} exists", profiles.display());
    let out = repo.join("target/perf/train");
    let binary = run::binary("instrumented", std::path::absolute(cabin)?, &out)?;
    let (scenarios, runs): (Vec<_>, Vec<_>) = recipe().into_iter().unzip();
    let ctx = run::Harness::new(repo, run::checkout(repo), out.clone(), &scenarios, None)?;
    for (scenario, &runs) in scenarios.iter().zip(&runs) {
        eprintln!("perf: training {} ({runs} runs)", scenario.name);
        train(
            &ctx,
            scenario,
            runs,
            &binary,
            &profiles.join(&scenario.name),
        )
        .with_context(|| format!("training {}", scenario.name))?;
    }
    let ran: Vec<_> = scenarios
        .iter()
        .zip(&runs)
        .map(|(s, runs)| json!({"name": s.name, "setup": s.setup, "args": s.args, "runs": runs}))
        .collect();
    let recipe = json!({
        "version": VERSION,
        "fixture_version": FIXTURE_VERSION,
        "scenarios": ran,
    });
    std::fs::write(
        profiles.join("recipe.json"),
        serde_json::to_vec_pretty(&recipe)?,
    )?;
    Ok(())
}

fn train(
    ctx: &run::Harness,
    scenario: &Scenario,
    runs: usize,
    binary: &run::Binary,
    counts: &Path,
) -> Result<()> {
    let mut scenario = scenario.clone();
    // Ninja runs steps through Cabin, several at a time. Their processes
    // merge into these four files, each under a lock.
    let pattern = counts.join("%4m.profraw");
    let pattern = pattern.to_str().context("a path that is not UTF-8")?;
    scenario
        .env
        .push(("LLVM_PROFILE_FILE".to_owned(), pattern.to_owned()));
    let prepared = run::prepare(ctx, &scenario, binary, &ctx.out.join(scenario.slug()))?;
    for _ in 0..runs {
        let output = run::run_checked(ctx, &scenario, binary, &prepared, None)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        ensure!(!stderr.contains("LLVM Profile"), "{stderr}");
    }
    let written: Vec<PathBuf> = std::fs::read_dir(counts)?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<_>>()?;
    ensure!(!written.is_empty(), "the runs wrote no counts");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::scenario::{catalog, write_fixture};

    /// The content of every file that `fixtures` write, but for a
    /// workspace's root manifest and a program that does nothing.
    fn contents(fixtures: impl Iterator<Item = Fixture>) -> BTreeSet<String> {
        let dir = assert_fs::TempDir::new().unwrap();
        let mut pending = Vec::new();
        for (index, fixture) in fixtures.enumerate() {
            pending.push(dir.path().join(index.to_string()));
            write_fixture(fixture, pending.last().unwrap()).unwrap();
        }
        let mut found = BTreeSet::new();
        while let Some(path) = pending.pop() {
            if path.is_dir() {
                let entries = std::fs::read_dir(path).unwrap();
                pending.extend(entries.map(|entry| entry.unwrap().path()));
            } else {
                found.insert(std::fs::read_to_string(path).unwrap());
            }
        }
        found.retain(|content| !content.starts_with("[workspace]"));
        found.remove("int main(void) { return 0; }\n");
        found
    }

    /// A gain on an input that the training has seen would say little
    /// about any other.
    #[test]
    fn no_measured_scenario_uses_an_input_of_the_training() {
        let trained = contents(recipe().into_iter().map(|(s, _)| s.fixture));
        let measured = contents(catalog().into_iter().map(|s| s.fixture));
        let shared: Vec<_> = trained.intersection(&measured).collect();
        assert!(shared.is_empty(), "{shared:?}");
        for family in FAMILIES {
            for other in fixture::FAMILIES {
                assert_ne!(family.prefix, other.prefix);
            }
        }
    }
}
