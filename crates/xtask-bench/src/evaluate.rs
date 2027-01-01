//! `cargo perf evaluate`: which of the builds of
//! [`xtask_dist::build::Config`] a release target should ship.
//!
//! `build` makes the binaries on their own target and `time` measures them
//! against the present build, `a`, in one run whose rounds take turns. A
//! build that gains enough is made and measured again in another job, and
//! `select` takes one only if both runs agree. The rules are fixed here,
//! not chosen after a look at the times:
//!
//! - Faster means at most 95% of `a`'s time in [`score::compare`]'s score,
//!   with the whole 99% interval below 100%.
//! - A costlier build must also take at most 97% of the time of each
//!   simpler one that qualifies, and one with a profile of the same build
//!   without it ([`Evidence::earns`]).
//! - A scenario whose wall time regressed in both runs by
//!   [`report::compare`]'s thresholds, or whose peak memory did, rules a
//!   build out.
//! - So does a difference in what Cabin does ([`behavior`]), a failed
//!   scenario, and a size or build time past [`is_affordable`].
//! - Without all scored scenarios, the present build stays.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, ensure};
use clap::Subcommand;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use xtask_bench::selection::{CANDIDATES, Checks, Evidence, is_affordable};
use xtask_dist::build::{self, Config, Record};

use crate::behavior;
use crate::report::{self, Results, Stats, Verdict};
use crate::run::{self, Runs, Schedule};
use crate::scenario::{self, Scenario};
use crate::score::{self, GROUPS, GUARDS, Ratio};

const FASTER: f64 = 0.95;
const WORTH_MORE: f64 = 0.97;

/// The label of a copy of `a`. Its distance from `a` is the run's noise.
const COPY: &str = "z";

const BUILDS: &str = "builds.json";
const RUN: &str = "run.json";
const DECISION: &str = "decision.json";
const REPLAY: &str = "replay.json";

#[derive(Subcommand)]
pub enum Evaluate {
    /// Build, package and check configurations for this host's target.
    Build {
        #[arg(long)]
        target: String,
        /// Labels separated by spaces.
        #[arg(long, default_value = "a b c d e f")]
        configs: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Compare what the binaries of `build` do, and time them.
    Time {
        #[arg(long)]
        out: PathBuf,
        /// Only check the setup, with few runs that decide nothing.
        #[arg(long)]
        smoke: bool,
    },
    /// Print the labels that a run asks to measure again in a fresh job.
    Finalists { run: PathBuf },
    /// Print the label that both runs select.
    Select {
        screen: PathBuf,
        /// Only there if the first run has finalists.
        confirm: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Build a configuration again from the profile of an earlier run, and
    /// compare the binaries.
    Replay {
        run: PathBuf,
        #[arg(long)]
        config: Config,
        #[arg(long)]
        out: PathBuf,
    },
    /// Print one table of the decisions below a directory.
    Report { dir: PathBuf },
}

/// What `build` made, by label.
#[derive(Debug, Serialize, Deserialize)]
struct Builds {
    target: String,
    /// The runner image, if its environment names one.
    image: Option<String>,
    candidates: BTreeMap<Config, Candidate>,
    /// The configurations that did not build, with the reason.
    failed: BTreeMap<Config, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Candidate {
    record: Record,
    archive_bytes: u64,
}

/// What `time` found.
#[derive(Debug, Serialize, Deserialize)]
struct Run {
    target: String,
    source: String,
    image: Option<String>,
    smoke: bool,
    candidates: BTreeMap<Config, Judged>,
    /// The copy of `a` against `a`.
    noise: Option<Ratio>,
    /// Scenarios that fail for `a` too, with the reason.
    excluded: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Judged {
    /// Against `a`.
    score: Option<Ratio>,
    /// Against the same build without a profile.
    profile_effect: Option<Ratio>,
    /// Each group's ratio and mean milliseconds saved per command.
    groups: Vec<(String, f64, f64)>,
    /// `scenario metric` pairs that regressed.
    regressed: BTreeSet<String>,
    qualifies: bool,
    /// Why it does not qualify.
    rejected: Vec<String>,
    /// The simpler builds that it takes at most 97% of the time of.
    beats: BTreeSet<Config>,
    /// Absent when the build failed.
    cost: Option<Cost>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Cost {
    sha256: String,
    build_seconds: f64,
    binary_bytes: u64,
    archive_bytes: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct Decision {
    target: String,
    source: String,
    selected: Config,
    /// For every configuration, why it was or was not taken.
    reasons: BTreeMap<Config, String>,
    screen: Run,
    confirm: Option<Run>,
}

pub fn run(repo: &Path, command: Evaluate) -> Result<()> {
    match command {
        Evaluate::Build {
            target,
            configs,
            out,
        } => {
            let configs = configs
                .split_whitespace()
                .map(str::parse)
                .collect::<Result<Vec<Config>>>()?;
            build_all(repo, &target, &configs, &out)
        }
        Evaluate::Time { out, smoke } => time(repo, &out, smoke),
        Evaluate::Finalists { run } => {
            println!("{}", labels(&finalists(&read(&run.join(RUN))?)));
            Ok(())
        }
        Evaluate::Select {
            screen,
            confirm,
            out,
        } => {
            let confirm = confirm.join(RUN);
            let confirm = confirm.exists().then(|| read(&confirm)).transpose()?;
            let decision = decide(read(&screen.join(RUN))?, confirm)?;
            fs::create_dir_all(&out)?;
            write(&out.join(DECISION), &decision)?;
            println!("{}", decision.selected);
            Ok(())
        }
        Evaluate::Replay { run, config, out } => replay(repo, &run, config, &out),
        Evaluate::Report { dir } => {
            let mut decisions: Vec<Decision> = below(&dir, DECISION)?;
            decisions.sort_by(|x, y| x.target.cmp(&y.target));
            print!("{}", table(&decisions, &below(&dir, REPLAY)?)?);
            Ok(())
        }
    }
}

fn build_all(repo: &Path, target: &str, configs: &[Config], out: &Path) -> Result<()> {
    // A cross build or an emulated run would say nothing about the target.
    let rustc = stdout(Command::new("rustc").arg("-vV"))?;
    ensure!(
        rustc.lines().any(|line| line == format!("host: {target}")),
        "this host is not {target}:\n{rustc}"
    );
    let mut candidates = BTreeMap::new();
    let mut failed = BTreeMap::new();
    for &config in configs {
        eprintln!("perf: building configuration {config}");
        match build_one(repo, target, config, out) {
            Ok(candidate) => {
                candidates.insert(config, candidate);
            }
            // Nothing can be compared without the present build.
            Err(error) if config == Config::A => return Err(error),
            Err(error) => {
                eprintln!("perf: configuration {config} FAILED: {error:#}");
                keep_logs(repo, &out.join(format!("failed/{config}")))?;
                failed.insert(config, format!("{error:#}"));
            }
        }
    }
    let image = std::env::var("ImageOS")
        .ok()
        .zip(std::env::var("ImageVersion").ok())
        .map(|(os, version)| format!("{os} {version}"));
    write(
        &out.join(BUILDS),
        &Builds {
            target: target.to_owned(),
            image,
            candidates,
            failed,
        },
    )
}

fn keep_logs(repo: &Path, to: &Path) -> Result<()> {
    for entry in fs::read_dir(repo.join(build::WORK))? {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "log") {
            copy(&path, &to.join(path.file_name().expect("a listed file")))?;
        }
    }
    Ok(())
}

/// Build as a release does, in a process of its own, and keep what it made.
fn build_one(repo: &Path, target: &str, config: Config, out: &Path) -> Result<Candidate> {
    let label = config.to_string();
    dist(
        repo,
        &["dist-build", "--target", target, "--config", &label],
    )?;
    let work = repo.join(build::WORK);
    let record: Record = read(&work.join(build::RECORD))?;
    let binary = binary(out, &label);
    copy(&release_binary(repo, target), &binary)?;
    copy(
        &work.join(build::RECORD),
        &out.join(format!("records/{label}.json")),
    )?;
    if config.pgo() {
        copy(&work.join(build::PROFILE), &profile(out, config))?;
    }

    // What a release does with the binary must work for each of them.
    let reference = ["--target", target, "--ref-name", "evaluation"];
    let sha = ["--sha", &record.source];
    let printed = dist(repo, &[&["dist-package"][..], &reference, &sha].concat())?;
    let archive = printed.trim();
    dist(repo, &[&["dist-check", archive][..], &reference].concat())?;
    let archive_bytes = fs::metadata(repo.join(archive))?.len();
    fs::remove_file(repo.join(archive))?;
    fs::remove_dir_all(repo.join(format!("{archive}.unpacked")))?;
    let package = archive.trim_end_matches(".tar.xz").trim_end_matches(".zip");
    fs::remove_dir_all(repo.join(package))?;
    Ok(Candidate {
        record,
        archive_bytes,
    })
}

fn time(repo: &Path, out: &Path, smoke: bool) -> Result<()> {
    let builds: Builds = read(&out.join(BUILDS))?;
    let out = std::path::absolute(out)?;
    for (config, candidate) in &builds.candidates {
        let found = build::digest(&fs::read(binary(&out, &config.to_string()))?);
        ensure!(
            found == candidate.record.sha256,
            "the binary of {config} is not the one its record names"
        );
    }
    copy(&binary(&out, "a"), &binary(&out, COPY))?;
    let labels = builds
        .candidates
        .keys()
        .map(Config::to_string)
        .chain([COPY.to_owned()]);

    let scenarios = scenarios();
    let checkout = run::checkout(repo);
    let work = out.join("runs");
    let ctx = run::Harness::new(repo, checkout, work.clone(), &scenarios, None)?;
    let binaries = labels
        .map(|label| run::binary(&label, binary(&out, &label), &work))
        .collect::<Result<Vec<_>>>()?;
    eprintln!("perf: comparing what the binaries do");
    let differences = behavior::differences(&ctx, &scenarios, &binaries)?;
    write(&out.join("behavior.json"), &differences)?;

    let schedule = Schedule {
        warmup: 2,
        runs: if smoke {
            Runs::Exact(5)
        } else {
            Runs::AtLeast(10)
        },
    };
    let results = run::suite(&ctx, &scenarios, &binaries, &schedule)?;
    for results in &results {
        write(
            &out.join(format!("results/{}.json", results.label)),
            results,
        )?;
    }
    report::write_report(&out, &results)?;
    let judged = judge(&out, &builds, &differences, &results, smoke)?;
    write(&out.join(RUN), &judged)?;
    let summary = summary(&judged, &results)?;
    fs::write(out.join("summary.md"), &summary)?;
    print!("{summary}");
    Ok(())
}

/// The scenarios of [`score`], scored ones first.
fn scenarios() -> Vec<Scenario> {
    let catalog = scenario::catalog();
    GROUPS
        .iter()
        .chain(&GUARDS)
        .flat_map(|(_, names)| *names)
        .map(|name| {
            let scenario = catalog.iter().find(|scenario| scenario.name == *name);
            scenario.expect("a scenario of the catalog").clone()
        })
        .collect()
}

fn judge(
    out: &Path,
    builds: &Builds,
    differences: &BTreeMap<String, Vec<String>>,
    results: &[Results],
    smoke: bool,
) -> Result<Run> {
    let of = |label: &str| results.iter().find(|results| results.label == label);
    let baseline = of("a").context("no results for a")?;
    let present = &builds.candidates[&Config::A];
    let copy_differs = differences.get(COPY).is_some_and(|found| !found.is_empty());
    let mut candidates = BTreeMap::new();
    for (&config, candidate) in &builds.candidates {
        let label = config.to_string();
        let results = of(&label).context("a build without results")?;
        let score = score::compare(baseline, results);
        let (mut qualifies, mut rejected) = (false, Vec::new());
        let mut regressed = BTreeSet::new();
        if config != Config::A {
            regressed = compare(out, baseline, results)?;
            let differs: &[String] = if copy_differs {
                &["so does a copy of a".to_owned()]
            } else {
                &differences[&label]
            };
            let failed = failures(baseline, results);
            (qualifies, rejected) = check(candidate, present, score, &failed, differs, smoke);
        }
        let control = of(&config.control().to_string()).filter(|_| config.pgo());
        if let Some(control) = control.filter(|control| control.label != baseline.label) {
            compare(out, control, results)?;
        }
        let beats = builds
            .candidates
            .keys()
            .copied()
            .filter(|&simpler| simpler < config)
            .filter(|simpler| {
                of(&simpler.to_string())
                    .and_then(|simpler| score::compare(simpler, results))
                    .is_some_and(|ratio| ratio.is_within(WORTH_MORE))
            })
            .collect();
        candidates.insert(
            config,
            Judged {
                score,
                profile_effect: control.and_then(|control| score::compare(control, results)),
                groups: score::by_group(baseline, results).unwrap_or_default(),
                regressed,
                qualifies,
                rejected,
                beats,
                cost: Some(Cost {
                    sha256: candidate.record.sha256.clone(),
                    build_seconds: candidate.record.total_seconds,
                    binary_bytes: candidate.record.bytes,
                    archive_bytes: candidate.archive_bytes,
                }),
            },
        );
    }
    for (&config, error) in &builds.failed {
        candidates.insert(config, Judged::failed(error));
    }
    Ok(Run {
        target: builds.target.clone(),
        source: present.record.source.clone(),
        image: builds.image.clone(),
        smoke,
        candidates,
        noise: of(COPY).and_then(|copy| score::compare(baseline, copy)),
        excluded: baseline
            .scenarios
            .iter()
            .filter(|scenario| !scenario.valid)
            .map(|scenario| (scenario.name.clone(), scenario.detail.clone()))
            .collect(),
    })
}

impl Judged {
    fn failed(error: &str) -> Self {
        Self {
            score: None,
            profile_effect: None,
            groups: Vec::new(),
            regressed: BTreeSet::new(),
            qualifies: false,
            rejected: vec![format!("the build failed: {error}")],
            beats: BTreeSet::new(),
            cost: None,
        }
    }
}

/// Whether a candidate passes every check of a run, and why not.
/// `failed` and `differs` are the scenarios that only it fails and what it
/// does otherwise than `a`.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn check(
    candidate: &Candidate,
    present: &Candidate,
    score: Option<Ratio>,
    failed: &[String],
    differs: &[String],
    smoke: bool,
) -> (bool, Vec<String>) {
    let seconds = candidate.record.total_seconds.ceil() as u64;
    let checks = Checks {
        is_full_run: !smoke,
        is_faster: score.is_some_and(|score| score.is_within(FASTER)),
        is_affordable: is_affordable(candidate.archive_bytes, present.archive_bytes, seconds),
        is_complete: failed.is_empty(),
        is_equivalent: differs.is_empty(),
    };
    let mut missed = Vec::new();
    if !checks.is_faster {
        missed.push(score.map_or_else(
            || "a scored scenario is missing".to_owned(),
            |score| format!("{} of a's time", percent(score)),
        ));
    }
    if !checks.is_affordable {
        let growth = candidate.archive_bytes as f64 / present.archive_bytes as f64;
        missed.push(format!(
            "too costly: {growth:.2} times a's archive, built in {seconds} s"
        ));
    }
    if !checks.is_complete {
        missed.push(format!("{} failed", failed.join(", ")));
    }
    if let [first, ..] = differs {
        let count = differs.len();
        missed.push(format!("behaves differently ({count}): {first}"));
    }
    if !checks.is_full_run {
        missed.push("a smoke run decides nothing".to_owned());
    }
    (checks.qualify(), missed)
}

/// The scenarios that only the candidate fails.
fn failures(baseline: &Results, candidate: &Results) -> Vec<String> {
    let passed = baseline.scenarios.iter().filter(|scenario| scenario.valid);
    passed
        .filter(|scenario| score::valid(candidate, &scenario.name).is_none())
        .map(|scenario| scenario.name.clone())
        .collect()
}

/// Write the harness's comparison of two binaries, and return what it
/// finds regressed in wall time or peak memory.
fn compare(out: &Path, baseline: &Results, candidate: &Results) -> Result<BTreeSet<String>> {
    let rows = report::compare(baseline, candidate);
    let dir = out.join(format!(
        "compare/{}-against-{}",
        candidate.label, baseline.label
    ));
    fs::create_dir_all(&dir)?;
    report::write_compare(&dir, baseline, candidate, &rows)?;
    Ok(rows
        .iter()
        .filter(|row| row.verdict == Verdict::Regressed && row.metric != "instructions")
        .map(|row| format!("{} {}", row.scenario, row.metric))
        .collect())
}

fn evidence(run: &Run) -> Evidence {
    let mut evidence = Evidence {
        qualifies: [false; CANDIDATES],
        beats: [[false; CANDIDATES]; CANDIDATES],
    };
    for (&config, judged) in &run.candidates {
        evidence.qualifies[config as usize] = judged.qualifies;
        for &simpler in &judged.beats {
            evidence.beats[config as usize][simpler as usize] = true;
        }
    }
    evidence
}

fn finalists(run: &Run) -> Vec<Config> {
    let again = evidence(run).finalists();
    Config::ALL
        .into_iter()
        .filter(|&config| again[config as usize] && run.candidates.contains_key(&config))
        .collect()
}

fn decide(screen: Run, confirm: Option<Run>) -> Result<Decision> {
    let again = finalists(&screen);
    let confirmed = confirm
        .as_ref()
        .map_or_default(|run| run.candidates.keys().copied().collect::<Vec<_>>());
    ensure!(
        confirmed == again,
        "the screen asks for {:?} again, and the second run has {:?}",
        labels(&again),
        labels(&confirmed)
    );
    if let Some(confirm) = &confirm {
        ensure!(
            (&screen.target, &screen.source) == (&confirm.target, &confirm.source),
            "the runs are of different targets or sources"
        );
    }
    // Without finalists the screen alone keeps the present build.
    let mut both = evidence(&screen);
    let mut reproduced = BTreeMap::new();
    if let Some(confirm) = &confirm {
        let mut regressed = [false; CANDIDATES];
        for (config, judged) in &confirm.candidates {
            let before = &screen.candidates[config].regressed;
            let twice: Vec<_> = before.intersection(&judged.regressed).cloned().collect();
            if !twice.is_empty() {
                regressed[*config as usize] = true;
                reproduced.insert(*config, twice);
            }
        }
        both = both.and(&evidence(confirm), &regressed);
    }
    let selected = Config::ALL[both.select()];
    let reasons = screen
        .candidates
        .iter()
        .map(|(&config, judged)| {
            let second = confirm.as_ref().and_then(|run| run.candidates.get(&config));
            let reason = if config == selected {
                match config {
                    Config::A => "the present build stays".to_owned(),
                    _ => "selected: both runs agree".to_owned(),
                }
            } else if config == Config::A {
                "the present build".to_owned()
            } else if let Some(twice) = reproduced.get(&config) {
                format!("regressed in both runs: {}", twice.join(", "))
            } else if !judged.rejected.is_empty() {
                format!("screen: {}", judged.rejected.join("; "))
            } else if let Some(second) = second.filter(|second| !second.rejected.is_empty()) {
                format!("second run: {}", second.rejected.join("; "))
            } else if config < selected {
                format!("qualifies, and {selected} gains enough on it")
            } else {
                "no sufficient gain on a simpler build".to_owned()
            };
            (config, reason)
        })
        .collect();
    Ok(Decision {
        target: screen.target.clone(),
        source: screen.source.clone(),
        selected,
        reasons,
        screen,
        confirm,
    })
}

#[derive(Serialize, Deserialize)]
struct Replayed {
    target: String,
    config: Config,
    first: String,
    again: String,
    identical: bool,
    /// Bytes that differ, when the binaries have one size.
    differing_bytes: Option<usize>,
}

fn replay(repo: &Path, run: &Path, config: Config, out: &Path) -> Result<()> {
    let builds: Builds = read(&run.join(BUILDS))?;
    let record = &builds
        .candidates
        .get(&config)
        .with_context(|| format!("the run has no build {config}"))?
        .record;
    let first = fs::read(binary(run, &config.to_string()))?;
    let profile = std::path::absolute(profile(run, config))?;
    let recorded = record.profile.as_ref().map(|profile| &profile.sha256);
    ensure!(
        (&record.source, &record.rustc) == (&build::source()?, &build::rustc()?),
        "the run was of another source or toolchain"
    );
    ensure!(
        record.sha256 == build::digest(&first)
            && recorded == Some(&build::digest(&fs::read(&profile)?)),
        "the binary or the profile of {config} is not the one its record names"
    );
    let label = config.to_string();
    let profile = profile.to_str().context("a path that is not UTF-8")?;
    dist(
        repo,
        &[
            "dist-build",
            "--target",
            &builds.target,
            "--config",
            &label,
            "--profile",
            profile,
        ],
    )?;
    let again = fs::read(release_binary(repo, &builds.target))?;
    let replayed = Replayed {
        target: builds.target.clone(),
        config,
        first: build::digest(&first),
        again: build::digest(&again),
        identical: first == again,
        differing_bytes: (first.len() == again.len())
            .then(|| first.iter().zip(&again).filter(|(a, b)| a != b).count()),
    };
    fs::create_dir_all(out)?;
    write(&out.join(REPLAY), &replayed)?;
    copy(&release_binary(repo, &builds.target), &binary(out, &label))?;
    println!("{}", serde_json::to_string_pretty(&replayed)?);
    Ok(())
}

/// What the files called `name` in `dir` and its directories hold: a
/// download of one artifact gets no directory of its own.
fn below<T: DeserializeOwned>(dir: &Path, name: &str) -> Result<Vec<T>> {
    let mut dirs = vec![dir.to_path_buf()];
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        dirs.push(entry?.path());
    }
    let mut found = Vec::new();
    for dir in dirs {
        let path = dir.join(name);
        if path.exists() {
            found.push(read(&path)?);
        }
    }
    Ok(found)
}

fn table(decisions: &[Decision], replays: &[Replayed]) -> Result<String> {
    let mut md = String::from("# Release builds\n\n");
    md.push_str("| Target | Selected | Time against a, screen | Second run | Profile's part | Build time | Binary | Archive |\n");
    md.push_str("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    for decision in decisions {
        let first = &decision.screen.candidates[&decision.selected];
        let second = decision
            .confirm
            .as_ref()
            .and_then(|run| run.candidates.get(&decision.selected));
        let score = |judged: Option<&Judged>| {
            judged
                .and_then(|judged| judged.score)
                .map_or("-".to_owned(), percent)
        };
        writeln!(
            md,
            "| {} | {} | {} | {} | {} | {} |",
            decision.target,
            decision.selected,
            score(Some(first)),
            score(second),
            second
                .or(Some(first))
                .and_then(|judged| judged.profile_effect)
                .map_or("-".to_owned(), percent),
            costs(first),
        )?;
    }
    for decision in decisions {
        writeln!(md, "\n## {}\n", decision.target)?;
        for (config, reason) in &decision.reasons {
            writeln!(md, "- {config}: {reason}")?;
        }
        // An earlier attempt of the run may have left another replay.
        let selected = &decision.screen.candidates[&decision.selected];
        let replayed = replays.iter().filter(|replay| {
            let first = selected.cost.as_ref().map(|cost| &cost.sha256);
            replay.target == decision.target && first == Some(&replay.first)
        });
        for replay in replayed {
            let outcome = match (replay.identical, replay.differing_bytes) {
                (true, _) => "gave the same binary".to_owned(),
                (false, Some(bytes)) => format!("gave a binary with {bytes} other bytes"),
                (false, None) => "gave a binary of another size".to_owned(),
            };
            writeln!(md, "- {} again from its profile {outcome}", replay.config)?;
        }
    }
    Ok(md)
}

fn summary(run: &Run, results: &[Results]) -> Result<String> {
    let mut md = format!("# {}\n\nSource {}", run.target, run.source);
    if let Some(image) = &run.image {
        write!(md, ", image {image}")?;
    }
    md.push_str(".\n\n");
    if let Some(noise) = run.noise {
        writeln!(
            md,
            "A copy of `a` took {} of its time; brackets hold 99% intervals.\n",
            percent(noise)
        )?;
    }
    md.push_str("| Build | Time against a |");
    for (group, _) in GROUPS {
        write!(md, " {group} |")?;
    }
    md.push_str(" Profile's part | Build time | Binary | Archive | Result |\n");
    md.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
    for (config, judged) in &run.candidates {
        write!(
            md,
            "| {config} | {} |",
            judged.score.map_or("-".to_owned(), percent)
        )?;
        for index in 0..GROUPS.len() {
            let cell = judged.groups.get(index).map_or("-".to_owned(), |group| {
                format!("{:.1}%, {:+.1} ms", group.1 * 100.0, -group.2)
            });
            write!(md, " {cell} |")?;
        }
        let result = if *config == Config::A {
            "present".to_owned()
        } else if judged.qualifies {
            "qualifies".to_owned()
        } else {
            judged.rejected.join("; ")
        };
        writeln!(
            md,
            " {} | {} | {} |",
            judged.profile_effect.map_or("-".to_owned(), percent),
            costs(judged),
            result.replace(['|', '\n'], " ")
        )?;
    }
    md.push('\n');
    for (config, judged) in &run.candidates {
        for regressed in &judged.regressed {
            writeln!(md, "- {config} regressed: {regressed}")?;
        }
    }
    for (scenario, detail) in &run.excluded {
        let detail = detail.lines().next().unwrap_or_default();
        writeln!(md, "- not measured: {scenario} ({detail})")?;
    }
    scenario_table(&mut md, results)?;
    Ok(md)
}

/// Every scenario's median for `a`, and each other binary's against it.
fn scenario_table(md: &mut String, results: &[Results]) -> Result<()> {
    let (baseline, others) = results.split_first().context("no results")?;
    md.push_str("\n| Group | Scenario | a |");
    for other in others {
        write!(md, " {} |", other.label)?;
    }
    md.push_str("\n| --- | --- | ---: |");
    md.push_str(&" ---: |".repeat(others.len()));
    md.push('\n');
    let median = |results: &Results, name: &str| {
        let scenario = score::valid(results, name)?;
        Some(Stats::of(&scenario.samples.wall_s)?.median * 1000.0)
    };
    for (group, names) in GROUPS.iter().chain(&GUARDS) {
        for name in *names {
            let Some(base) = median(baseline, name) else {
                continue;
            };
            write!(md, "| {group} | {name} | {base:.1} ms |")?;
            for other in others {
                let cell = median(other, name).map_or("failed".to_owned(), |ms| {
                    format!("{:.1}%", ms / base * 100.0)
                });
                write!(md, " {cell} |")?;
            }
            md.push('\n');
        }
    }
    Ok(())
}

fn percent(ratio: Ratio) -> String {
    format!(
        "{:.1}% [{:.1}, {:.1}]",
        ratio.share * 100.0,
        ratio.low * 100.0,
        ratio.high * 100.0
    )
}

/// The cells for the build's time and the sizes of its binary and archive.
#[allow(clippy::cast_precision_loss)]
fn costs(judged: &Judged) -> String {
    let mib = |bytes: u64| bytes as f64 / 1_048_576.0;
    judged.cost.as_ref().map_or("- | - | -".to_owned(), |cost| {
        format!(
            "{:.0} s | {:.2} MiB | {:.2} MiB",
            cost.build_seconds,
            mib(cost.binary_bytes),
            mib(cost.archive_bytes)
        )
    })
}

fn labels(configs: &[Config]) -> String {
    let labels: Vec<_> = configs.iter().map(Config::to_string).collect();
    labels.join(" ")
}

fn binary(out: &Path, label: &str) -> PathBuf {
    out.join("bin").join(label).join(program())
}

fn release_binary(repo: &Path, target: &str) -> PathBuf {
    repo.join(format!("target/{target}/release"))
        .join(program())
}

fn program() -> String {
    format!("cabin{}", std::env::consts::EXE_SUFFIX)
}

fn profile(out: &Path, config: Config) -> PathBuf {
    out.join(format!("profiles/{config}.profdata"))
}

/// Run one of `xtask-dist`'s aliases and return what it printed.
fn dist(repo: &Path, arguments: &[&str]) -> Result<String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    stdout(Command::new(cargo).args(arguments).current_dir(repo))
}

fn stdout(command: &mut Command) -> Result<String> {
    let output = command
        .stderr(std::process::Stdio::inherit())
        .output()
        .with_context(|| format!("running {command:?}"))?;
    ensure!(output.status.success(), "{command:?}: {}", output.status);
    Ok(String::from_utf8(output.stdout)?)
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to.parent().context("no parent")?)?;
    fs::copy(from, to).with_context(|| format!("copying {}", from.display()))?;
    Ok(())
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
}

fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    fs::create_dir_all(path.parent().context("no parent")?)?;
    fs::write(path, serde_json::to_vec_pretty(value)?)
        .with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::tests::results;

    /// A run of `configs`: each with its share of `a`'s time.
    fn measured(configs: &[(Config, f64)], change: impl Fn(&mut Builds, &mut Vec<Results>)) -> Run {
        let out = assert_fs::TempDir::new().unwrap();
        let record = |config: Config| Record {
            config,
            target: "triple".to_owned(),
            source: "0123abc".to_owned(),
            rustc: String::new(),
            link: String::new(),
            sha256: String::new(),
            bytes: 1000,
            profile: None,
            compile_seconds: 1.0,
            total_seconds: 1.0,
            disk_bytes: 1,
            peak_rss_bytes: None,
        };
        let mut builds = Builds {
            target: "triple".to_owned(),
            image: None,
            candidates: configs
                .iter()
                .map(|&(config, _)| {
                    let candidate = Candidate {
                        record: record(config),
                        archive_bytes: 1000,
                    };
                    (config, candidate)
                })
                .collect(),
            failed: BTreeMap::new(),
        };
        let mut all: Vec<Results> = configs
            .iter()
            .map(|&(config, share)| {
                let scenarios = GROUPS
                    .iter()
                    .chain(&GUARDS)
                    .flat_map(|(_, names)| *names)
                    .map(|name| {
                        let wall = (0..20).map(|round| share * (0.1 + f64::from(round % 5) * 1e-4));
                        (*name, wall.collect(), true)
                    });
                results(&config.to_string(), scenarios.collect())
            })
            .collect();
        change(&mut builds, &mut all);
        let differences = configs
            .iter()
            .map(|(config, _)| (config.to_string(), Vec::new()))
            .collect();
        judge(out.path(), &builds, &differences, &all, false).unwrap()
    }

    fn plain(configs: &[(Config, f64)]) -> Run {
        measured(configs, |_, _| ())
    }

    #[test]
    fn a_gain_in_both_runs_is_selected() {
        use Config::{A, B, C, D, E};
        let screen = [(A, 1.0), (B, 0.9), (C, 0.89), (D, 0.8), (E, 0.7)];
        assert_eq!(finalists(&plain(&screen)), [A, B, C, D, E]);
        let decision = decide(plain(&screen), Some(plain(&screen))).unwrap();
        assert_eq!(decision.selected, E);

        // The profile's gain does not show again, while fewer units do.
        let second = [(A, 1.0), (B, 0.9), (C, 0.89), (D, 0.96), (E, 0.89)];
        let decision = decide(plain(&screen), Some(plain(&second))).unwrap();
        assert_eq!(decision.selected, B);

        let second = [(A, 1.0), (B, 0.99), (C, 1.0), (D, 0.98), (E, 0.97)];
        let decision = decide(plain(&screen), Some(plain(&second))).unwrap();
        assert_eq!(decision.selected, A);
        assert!(decision.reasons[&E].starts_with("second run: 97.0%"));
    }

    #[test]
    fn the_present_build_stays_without_a_finalist() {
        let screen = plain(&[(Config::A, 1.0), (Config::B, 0.96)]);
        assert!(finalists(&screen).is_empty());
        assert_eq!(decide(screen, None).unwrap().selected, Config::A);
    }

    #[test]
    fn the_report_finds_decisions_beside_and_below() {
        let dir = assert_fs::TempDir::new().unwrap();
        let screen = || plain(&[(Config::A, 1.0), (Config::B, 0.96)]);
        write(&dir.path().join(DECISION), &decide(screen(), None).unwrap()).unwrap();
        let count = || below::<Decision>(dir.path(), DECISION).unwrap().len();
        assert_eq!(count(), 1);
        let other = dir.path().join("release-build-decision-other");
        write(&other.join(DECISION), &decide(screen(), None).unwrap()).unwrap();
        assert_eq!(count(), 2);
    }

    #[test]
    fn a_missing_or_foreign_second_run_decides_nothing() {
        let run = || plain(&[(Config::A, 1.0), (Config::B, 0.9), (Config::C, 0.8)]);
        let decision = decide(run(), Some(run())).unwrap();
        assert_eq!(decision.selected, Config::C);
        assert_eq!(
            decision.reasons[&Config::B],
            "qualifies, and c gains enough on it"
        );
        assert!(decide(run(), None).is_err());
        assert!(decide(run(), Some(plain(&[(Config::A, 1.0)]))).is_err());
        let mut elsewhere = run();
        elsewhere.target = "other".to_owned();
        assert!(decide(run(), Some(elsewhere)).is_err());
        let mut later = run();
        later.source = "4567def".to_owned();
        assert!(decide(run(), Some(later)).is_err());
    }

    #[test]
    fn a_faster_build_is_rejected_for_what_else_it_does() {
        let configs = [(Config::A, 1.0), (Config::B, 0.8)];
        let rejected = |run: Run| {
            assert!(finalists(&run).is_empty());
            run.candidates[&Config::B].rejected.join("; ")
        };
        let larger = measured(&configs, |builds, _| {
            builds.candidates.get_mut(&Config::B).unwrap().archive_bytes = 1300;
        });
        assert_eq!(
            rejected(larger),
            "too costly: 1.30 times a's archive, built in 1 s"
        );
        let slow = measured(&configs, |builds, _| {
            let record = &mut builds.candidates.get_mut(&Config::B).unwrap().record;
            record.total_seconds = 3600.0;
        });
        assert_eq!(
            rejected(slow),
            "too costly: 1.00 times a's archive, built in 3600 s"
        );
        // The scenario of a failure is a guard, so there is a score.
        let failing = measured(&configs, |_, results| {
            let failure = |s: &&mut report::ScenarioResult| s.name == "resolve/conflict";
            results[1].scenarios.iter_mut().find(failure).unwrap().valid = false;
        });
        assert_eq!(rejected(failing), "resolve/conflict failed");
    }

    #[test]
    fn a_failed_build_leaves_the_others_their_chance() {
        use Config::{A, B, C};
        let run = || {
            measured(&[(A, 1.0), (C, 0.8)], |builds, _| {
                builds.failed.insert(B, "no memory".to_owned());
            })
        };
        let decision = decide(run(), Some(run())).unwrap();
        assert_eq!(decision.selected, C);
        assert_eq!(decision.reasons[&B], "screen: the build failed: no memory");
        assert!(
            table(&[decision], &[])
                .unwrap()
                .contains("| triple | c | 80.0%")
        );
    }

    #[test]
    fn a_regression_rules_a_build_out_when_it_shows_twice() {
        let configs = [(Config::A, 1.0), (Config::B, 0.8)];
        let regressing = |name: &'static str| {
            measured(&configs, |_, results| {
                let scenario = results[1].scenarios.iter_mut().find(|s| s.name == name);
                for wall in &mut scenario.unwrap().samples.wall_s {
                    *wall *= 1.5;
                }
            })
        };
        let first = || regressing("startup/version");
        assert_eq!(finalists(&first()), [Config::A, Config::B]);
        let once = decide(first(), Some(regressing("build/noop-c"))).unwrap();
        assert_eq!(once.selected, Config::B);
        let twice = decide(first(), Some(first())).unwrap();
        assert_eq!(twice.selected, Config::A);
        assert_eq!(
            twice.reasons[&Config::B],
            "regressed in both runs: startup/version wall"
        );
    }
}
