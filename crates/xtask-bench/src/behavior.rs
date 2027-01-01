//! Whether two builds of one Cabin do the same: what a command prints,
//! how it ends, and every file that it leaves.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result};
use regex::Regex;
use xtask_dist::build::digest;

use crate::run::{self, Binary, Harness};
use crate::scenario::Scenario;

/// What one scenario left, by what it is: the exit status, an output
/// stream, or a file. Two runs of one binary give the same.
type Trace = BTreeMap<String, String>;

/// Run each scenario once with every binary and name what differs from the
/// first. All of them work at one path, under one name, for Cabin writes
/// both into its files.
pub fn differences(
    ctx: &Harness,
    scenarios: &[Scenario],
    binaries: &[Binary],
) -> Result<BTreeMap<String, Vec<String>>> {
    let place = ctx.out.join("behavior");
    let mut traces = Vec::new();
    for binary in binaries {
        if place.exists() {
            fs::remove_dir_all(&place)?;
        }
        fs::create_dir_all(&place)?;
        let path = place.join(binary.path.file_name().context("no file name")?);
        fs::copy(&binary.path, &path)?;
        let same_place = run::binary(&binary.label, path, &ctx.out)?;
        let mut all = Trace::new();
        for scenario in scenarios {
            let work = place.join(scenario.slug());
            for (what, found) in trace(ctx, scenario, &same_place, &work) {
                all.insert(format!("{}: {what}", scenario.name), found);
            }
            let _ = fs::remove_dir_all(&work);
        }
        traces.push((binary.label.clone(), all));
    }
    let (_, first) = &traces[0];
    Ok(traces[1..]
        .iter()
        .map(|(label, trace)| (label.clone(), differing(first, trace)))
        .collect())
}

fn differing(first: &Trace, other: &Trace) -> Vec<String> {
    let keys: BTreeSet<&String> = first.keys().chain(other.keys()).collect();
    keys.into_iter()
        .filter(|key| first.get(*key) != other.get(*key))
        .cloned()
        .collect()
}

/// A scenario that this host cannot run fails alike for every build, with
/// the same message.
fn trace(ctx: &Harness, scenario: &Scenario, binary: &Binary, work: &Path) -> Trace {
    let run = || {
        let prepared = run::prepare(ctx, scenario, binary, work)?;
        let output = run::run_checked(ctx, scenario, binary, &prepared, None)?;
        let mut trace = Trace::from([
            ("exit status".to_owned(), output.status.to_string()),
            ("stdout".to_owned(), text(&output.stdout)),
            ("stderr".to_owned(), text(&output.stderr)),
        ]);
        files(&prepared.dir, &mut trace)?;
        anyhow::Ok(trace)
    };
    run().unwrap_or_else(|error| {
        let message = format!("{error:#}");
        Trace::from([("failure".to_owned(), text(message.as_bytes()))])
    })
}

/// Printed text without the durations in it. The packages that Ninja
/// compiles at the same time are announced as they finish, so the lines
/// that do so are put in order.
fn text(bytes: &[u8]) -> String {
    let duration = Regex::new(r"\b\d+(\.\d+)?(ms|s)\b").expect("a valid pattern");
    let text = String::from_utf8_lossy(bytes);
    let text = duration.replace_all(&text, "<time>");
    let is_package = |line: &&str| line.trim_start().starts_with("Compiling ");
    let lines = || text.split_inclusive('\n');
    let mut announced: Vec<&str> = lines().filter(is_package).collect();
    announced.sort_unstable();
    let mut announced = announced.into_iter();
    lines()
        .map(|line| {
            if is_package(&line) {
                announced.next().unwrap_or(line)
            } else {
                line
            }
        })
        .collect()
}

/// Every file below `dir` with the digest of its content. These hold times
/// or an order of finishing:
/// - what Ninja built, which counts by its name;
/// - Ninja's log, which counts by its outputs and their commands' hashes;
/// - Ninja's dependency log and the linker's side files, by their names;
/// - what Cabin's cleanup remembers, which counts the days, by its names.
fn files(dir: &Path, trace: &mut Trace) -> Result<()> {
    let mut found = Vec::new();
    walk(dir, &mut found)?;
    let mut built = BTreeSet::new();
    for path in &found {
        if path.ends_with(".ninja_log") {
            let log = fs::read_to_string(dir.join(path))?;
            let mut steps: Vec<(&str, &str)> = log
                .lines()
                .filter_map(|line| line.rsplit_once('\t'))
                .filter_map(|(line, hash)| Some((line.rsplit_once('\t')?.1, hash)))
                .collect();
            steps.sort_unstable();
            trace.insert(path.clone(), format!("{steps:?}"));
            built.extend(steps.iter().map(|(output, _)| output.replace('\\', "/")));
        }
    }
    let root = dir.display().to_string().replace('\\', "/");
    for path in found {
        let extension = Path::new(&path).extension().and_then(|e| e.to_str());
        let content = if built.contains(&format!("{root}/{path}"))
            || path.ends_with(".ninja_deps")
            || path.contains(".cabin-gc/")
            || matches!(extension, Some("pdb" | "ilk" | "exp"))
        {
            "present".to_owned()
        } else {
            digest(&fs::read(dir.join(&path))?)
        };
        trace.entry(path).or_insert(content);
    }
    Ok(())
}

/// The files below `dir`, with `/` between the parts of their paths.
fn walk(dir: &Path, found: &mut Vec<String>) -> Result<()> {
    let mut pending = vec![(dir.to_path_buf(), String::new())];
    while let Some((directory, prefix)) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if entry.file_type()?.is_dir() {
                pending.push((entry.path(), format!("{name}/")));
            } else {
                found.push(name);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn traced(log: &str, files_: &[(&str, &str)]) -> Trace {
        let dir = assert_fs::TempDir::new().unwrap();
        let root = dir.path().display().to_string().replace('\\', "/");
        fs::create_dir_all(dir.path().join("build/dev")).unwrap();
        fs::create_dir(dir.path().join("build/.cabin-gc")).unwrap();
        fs::write(
            dir.path().join("build/dev/.ninja_log"),
            log.replace("ROOT", &root),
        )
        .unwrap();
        for (path, content) in files_ {
            fs::write(dir.path().join(path), content).unwrap();
        }
        let mut trace = Trace::new();
        files(dir.path(), &mut trace).unwrap();
        // The commands' hashes stand for paths, which differ here.
        for content in trace.values_mut() {
            *content = content.replace(&root, "ROOT");
        }
        trace
    }

    #[test]
    fn only_times_and_compiled_content_may_differ() {
        let first = traced(
            "1\t9\t55\tROOT/build/dev/a.o\taa\n2\t8\t56\tROOT/build/dev/b.o\tbb\n",
            &[
                ("build/dev/a.o", "1"),
                ("build/dev/build.ninja", "rule"),
                ("build/.cabin-gc/state.json", "20819"),
                ("build/.cabin-gc/catalog.json", "1"),
            ],
        );
        let later = traced(
            "3\t7\t99\tROOT/build/dev/b.o\tbb\n4\t6\t98\tROOT/build/dev/a.o\taa\n",
            &[
                ("build/dev/a.o", "2"),
                ("build/dev/build.ninja", "rule"),
                ("build/.cabin-gc/state.json", "20820"),
                ("build/.cabin-gc/catalog.json", "2"),
            ],
        );
        assert!(differing(&first, &later).is_empty());

        let other_plan = traced(
            "1\t9\t55\tROOT/build/dev/a.o\taa\n2\t8\t56\tROOT/build/dev/b.o\tcc\n",
            &[("build/dev/build.ninja", "another"), ("cabin.lock", "")],
        );
        assert_eq!(
            differing(&first, &other_plan),
            [
                "build/.cabin-gc/catalog.json",
                "build/.cabin-gc/state.json",
                "build/dev/.ninja_log",
                "build/dev/a.o",
                "build/dev/build.ninja",
                "cabin.lock",
            ]
        );
    }

    #[test]
    fn durations_are_no_difference_but_other_numbers_are() {
        let line = |line: &str| text(line.as_bytes());
        assert_eq!(line("Finished in 1.23s"), line("Finished in 0.4s"));
        assert_eq!(line("waited 12ms"), line("waited 9ms"));
        assert_ne!(line("locked 12 packages"), line("locked 9 packages"));
        assert_ne!(line("cabin 0.18.0\n"), line("cabin 0.18.0"));
    }

    #[test]
    fn only_the_order_of_compiled_packages_may_differ() {
        let first = text(b"  Compiling a v1\n  Compiling b v1\nwarning: x\nwarning: y\n");
        let same = text(b"  Compiling b v1\n  Compiling a v1\nwarning: x\nwarning: y\n");
        assert_eq!(first, same);
        let other = text(b"  Compiling a v1\n  Compiling c v1\nwarning: x\nwarning: y\n");
        assert_ne!(first, other);
        let warned = text(b"  Compiling a v1\n  Compiling b v1\nwarning: y\nwarning: x\n");
        assert_ne!(first, warned);
    }
}
