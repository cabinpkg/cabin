//! The release binary's build (`cargo dist-build`) in one of the
//! configurations that `cargo perf evaluate` compares. [`SHIPPED`] names
//! the one of each release archive.
//!
//! A configuration with a profile compiles Cabin twice. The first binary
//! counts what runs while `cargo perf train` uses it. `llvm-profdata` of
//! the same toolchain merges the counts, and the second compile optimizes
//! with them. The flags reach only the crates built for `--target`, so
//! build scripts, procedural macros and this tool stay out of the profile.
//!
//! Everything lives below `target/dist-build`, which each build empties
//! first: no object or profile of an earlier build can reach this one. The
//! binary then goes to `target/<target>/release`, where `cargo
//! dist-package` takes it from, and `record.json` says how it was made.
//!
//! Verus cannot check the text that Cargo and `llvm-profdata` print, from
//! which a build that did not go as configured is refused.
//! `tests/release_build.rs` covers each refusal.

use std::fmt;
use std::fs::{self, File};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest as _, Sha256};
use vstd::prelude::*;

/// Where a build works, and leaves its record and merged profile.
pub const WORK: &str = "target/dist-build";
pub const RECORD: &str = "record.json";
pub const PROFILE: &str = "merged.profdata";

/// Crates that the training must have run. A profile without one of them
/// has lost a part of the recipe.
const TRAINED: [&str; 12] = [
    "cabin_artifact",
    "cabin_build",
    "cabin_index",
    "cabin_lockfile",
    "cabin_manifest",
    "cabin_ninja",
    "cabin_package",
    "cabin_resolver",
    "cabin_toolchain",
    "cabin_vendor",
    "cabin_workspace",
    "pubgrub",
];

verus! {

/// How a release binary is compiled, the simplest and cheapest first. `A`
/// is the workspace's release profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Config {
    A,
    B,
    C,
    D,
    E,
    F,
}

impl Config {
    pub open spec fn spec_pgo(self) -> bool {
        self is D || self is E || self is F
    }

    /// Whether a profile guides the build.
    pub fn pgo(self) -> (pgo: bool)
        ensures
            pgo == self.spec_pgo(),
    {
        matches!(self, Config::D | Config::E | Config::F)
    }

    /// The same settings without a profile.
    #[must_use]
    pub fn control(self) -> (control: Config)
        ensures
            !control.spec_pgo(),
            !self.spec_pgo() ==> control == self,
            control.spec_settings() == self.spec_settings(),
    {
        match self {
            Config::D => Config::A,
            Config::E => Config::B,
            Config::F => Config::C,
            plain => plain,
        }
    }

    /// Fat instead of thin LTO, and one codegen unit instead of Cargo's
    /// default.
    pub open spec fn spec_settings(self) -> (bool, bool) {
        (self is C || self is F, !(self is A || self is D))
    }

    fn settings(self) -> (settings: (bool, bool))
        ensures
            settings == self.spec_settings(),
    {
        (matches!(self, Config::C | Config::F), !matches!(self, Config::A | Config::D))
    }
}

/// The targets of the release archives, each with the build that its
/// archive ships. The "Release builds" workflow measures which one a
/// target earns; `Config::A` needs no measurement (RELEASING.md).
pub const SHIPPED: [(&str, Config); 5] = [
    ("x86_64-unknown-linux-gnu", Config::D),
    ("aarch64-unknown-linux-gnu", Config::D),
    ("aarch64-apple-darwin", Config::A),
    ("x86_64-pc-windows-msvc", Config::A),
    ("aarch64-pc-windows-msvc", Config::A),
];

/// The build to make for `target`: the one asked for, or what [`SHIPPED`]
/// says of the target.
pub fn choose(asked: Option<Config>, target: &str) -> (config: Option<Config>)
    ensures
        asked is Some ==> config == asked,
        asked is None ==> match config {
            Some(config) => exists|i: int| 0 <= i < SHIPPED@.len()
                && (#[trigger] SHIPPED@[i]).0@ == target@ && SHIPPED@[i].1 == config,
            None => forall|i: int| 0 <= i < SHIPPED@.len() ==>
                (#[trigger] SHIPPED@[i]).0@ != target@,
        },
{
    if asked.is_some() {
        return asked;
    }
    let shipped = SHIPPED;
    for entry in seen: shipped.as_slice()
        invariant
            asked is None,
            shipped@ == SHIPPED@,
            forall|i: int| 0 <= i < seen.index() ==> (#[trigger] SHIPPED@[i]).0@ != target@,
    {
        assert(SHIPPED@[seen.index() as int] == *entry);
        if entry.0 == target {
            return Some(entry.1);
        }
    }
    None
}

} // verus!

impl Config {
    pub const ALL: [Self; 6] = [Self::A, Self::B, Self::C, Self::D, Self::E, Self::F];

    /// What the configuration changes in the release profile.
    fn overrides(self) -> Vec<(&'static str, &'static str)> {
        let (fat, one_unit) = self.settings();
        let mut overrides = Vec::new();
        if fat {
            overrides.push(("CARGO_PROFILE_RELEASE_LTO", "fat"));
        }
        if one_unit {
            overrides.push(("CARGO_PROFILE_RELEASE_CODEGEN_UNITS", "1"));
        }
        overrides
    }

    /// The flags that the command of the final link must show.
    fn expected_flags(self) -> Vec<&'static str> {
        let (fat, one_unit) = self.settings();
        let mut flags = vec![
            "-C opt-level=3 ",
            if fat { "-C lto=fat " } else { "-C lto=thin " },
        ];
        if one_unit {
            flags.push("-C codegen-units=1 ");
        }
        flags
    }
}

impl fmt::Display for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::A => "a",
            Self::B => "b",
            Self::C => "c",
            Self::D => "d",
            Self::E => "e",
            Self::F => "f",
        })
    }
}

impl FromStr for Config {
    type Err = anyhow::Error;

    fn from_str(label: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|config| config.to_string() == label)
            .with_context(|| format!("no configuration {label:?}: use a, b, c, d, e or f"))
    }
}

// Verus cannot read what serde derives for an enum.
impl Serialize for Config {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Config {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let label = String::deserialize(deserializer)?;
        label.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug)]
pub struct Arguments {
    pub target: String,
    pub config: Config,
    /// Optimize with this merged profile instead of training a new one.
    pub profile: Option<PathBuf>,
}

/// How a binary was made. Seconds are wall time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub config: Config,
    pub target: String,
    /// `git rev-parse HEAD`.
    pub source: String,
    /// `rustc -vV`.
    pub rustc: String,
    /// The arguments of the rustc call that linked the binary.
    pub link: String,
    pub sha256: String,
    pub bytes: u64,
    pub profile: Option<Profile>,
    /// The optimizing compile, from nothing.
    pub compile_seconds: f64,
    /// The whole build: with a profile, both compiles and the training.
    pub total_seconds: f64,
    /// What Cargo's directories of this build held at their largest.
    pub disk_bytes: u64,
    /// The largest process of the build. Unix only.
    pub peak_rss_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub sha256: String,
    /// What `cargo perf train` ran; `None` for a given profile.
    pub recipe: Option<serde_json::Value>,
    /// Functions in the profile, and those among them that ran.
    pub functions: usize,
    pub trained_functions: usize,
}

/// Build the binary and write its record.
///
/// # Errors
///
/// A build or training that failed, a profile that does not fit the
/// source, and a build that did not get the configuration's flags.
pub fn run(arguments: &Arguments) -> Result<Record> {
    let started = Instant::now();
    let root = std::env::current_dir()?;
    let work = root.join(WORK);
    // Before the directory is emptied, which may hold it.
    let given = arguments
        .profile
        .as_deref()
        .map(|path| fs::read(path).with_context(|| format!("reading {}", path.display())))
        .transpose()?;
    ensure!(
        given.is_none() || arguments.config.pgo(),
        "configuration {} takes no profile",
        arguments.config
    );
    if work.exists() {
        fs::remove_dir_all(&work).with_context(|| format!("emptying {}", work.display()))?;
    }
    fs::create_dir_all(&work)?;

    let merged = work.join(PROFILE);
    let mut disk_bytes = 0;
    let profile = if arguments.config.pgo() {
        let profdata = profdata()?;
        let recipe = match given {
            Some(profile) => {
                fs::write(&merged, profile)?;
                None
            }
            None => Some(train(arguments, &work, &profdata, &mut disk_bytes)?),
        };
        Some(inspect(&profdata, &merged, recipe)?)
    } else {
        None
    };

    let flags: Vec<_> = profile
        .iter()
        .map(|_| format!("-Cprofile-use={}", merged.display()))
        .collect();
    let compiling = Instant::now();
    let built = compile(arguments, &work.join("optimized"), &flags)?;
    let compile_seconds = compiling.elapsed().as_secs_f64();
    let release = root.join(format!("target/{}/release", arguments.target));
    fs::create_dir_all(&release)?;
    let binary = release.join(BINARY);
    // Cargo's own may be a hard link to the file that it reuses.
    if binary.exists() {
        fs::remove_file(&binary)?;
    }
    fs::copy(&built.binary, &binary).with_context(|| format!("copying to {}", binary.display()))?;
    let program = fs::read(&binary)?;

    let record = Record {
        config: arguments.config,
        target: arguments.target.clone(),
        source: source()?,
        rustc: rustc()?,
        link: built.link,
        sha256: digest(&program),
        bytes: program.len() as u64,
        profile,
        compile_seconds,
        total_seconds: started.elapsed().as_secs_f64(),
        disk_bytes: disk_bytes.max(size(&work)?),
        peak_rss_bytes: peak_rss(),
    };
    fs::remove_dir_all(work.join("optimized"))?;
    fs::write(work.join(RECORD), serde_json::to_vec_pretty(&record)?)?;
    Ok(record)
}

const BINARY: &str = if cfg!(windows) { "cabin.exe" } else { "cabin" };

/// Compile an instrumented binary, train it, and merge what it counted
/// into [`PROFILE`]. Returns the recipe.
fn train(
    arguments: &Arguments,
    work: &Path,
    profdata: &Path,
    disk_bytes: &mut u64,
) -> Result<serde_json::Value> {
    // A run that the training does not ask for, such as `--version`,
    // writes its counts here, and no one reads them.
    let elsewhere = work.join("untrained");
    let mut flags = vec![format!("-Cprofile-generate={}", elsewhere.display())];
    if arguments.target == "aarch64-pc-windows-msvc" {
        // link.exe pads sections here that LLVM's profile runtime takes to
        // be unpadded: the second process to merge its counts crashes
        // (https://github.com/rust-lang/rust/issues/156675).
        flags.push("-Clinker=rust-lld".to_owned());
    }
    let directory = work.join("instrumented");
    let built = compile(arguments, &directory, &flags)?;
    let raw = work.join("raw");
    let trained = cargo()
        .args(["perf", "train", "--cabin"])
        .arg(&built.binary)
        .arg("--profiles")
        .arg(&raw)
        .status()
        .context("running cargo perf train")?;
    ensure!(trained.success(), "the training failed");

    let inputs = work.join("profiles.txt");
    let mut list = String::new();
    for path in files(&raw)? {
        if path
            .extension()
            .is_some_and(|extension| extension == "profraw")
        {
            list.push_str(path.to_str().context("a profile path that is not UTF-8")?);
            list.push('\n');
        }
    }
    fs::write(&inputs, list)?;
    let merge = Command::new(profdata)
        .args(["merge", "--failure-mode=any", "--input-files"])
        .arg(&inputs)
        .arg("--output")
        .arg(work.join(PROFILE))
        .output()
        .context("running llvm-profdata merge")?;
    let diagnostics = String::from_utf8_lossy(&merge.stderr);
    ensure!(
        merge.status.success() && diagnostics.trim().is_empty(),
        "llvm-profdata merge: {}: {diagnostics}",
        merge.status
    );
    *disk_bytes = size(work)?;
    fs::remove_dir_all(&directory)?;
    Ok(serde_json::from_slice(&fs::read(raw.join("recipe.json"))?)?)
}

/// Read `merged` back, and refuse it unless the training reached every
/// part of Cabin that it is for.
fn inspect(profdata: &Path, merged: &Path, recipe: Option<serde_json::Value>) -> Result<Profile> {
    let shown = output(
        profdata,
        &[
            "show",
            "--all-functions",
            "--counts",
            &merged.display().to_string(),
        ],
    )?;
    let counted = counted(&shown);
    let ran: Vec<&str> = counted
        .iter()
        .filter(|(_, ran)| *ran)
        .map(|(name, _)| *name)
        .collect();
    let reached: Vec<String> = TRAINED
        .into_iter()
        .filter(|name| ran.iter().any(|symbol| names(symbol, name)))
        .map(str::to_owned)
        .collect();
    let missing = crate::origins::missing(&TRAINED.map(str::to_owned), &reached)
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    ensure!(
        missing.is_empty(),
        "the profile counts nothing in {}",
        missing.join(", ")
    );
    Ok(Profile {
        sha256: digest(&fs::read(merged)?),
        recipe,
        functions: counted.len(),
        trained_functions: ran.len(),
    })
}

/// The functions that `llvm-profdata show --all-functions --counts` lists,
/// each with whether any of its blocks ran.
fn counted(shown: &str) -> Vec<(&str, bool)> {
    let mut functions = Vec::new();
    let mut name = None;
    for line in shown.lines() {
        if let Some(blocks) = line.strip_prefix("    Block counts: [") {
            let ran = blocks.contains(|digit| ('1'..='9').contains(&digit));
            functions.extend(name.map(|name| (name, ran)));
        } else if let Some(function) = line.strip_prefix("  ").and_then(|l| l.strip_suffix(':')) {
            name = Some(function);
        }
    }
    functions
}

/// Whether a mangled `symbol` names the crate `name`: both of Rust's
/// manglings spell an identifier after its length.
fn names(symbol: &str, name: &str) -> bool {
    symbol.contains(&format!("{}{name}", name.len()))
}

struct Built {
    binary: PathBuf,
    link: String,
}

/// `cargo build` of Cabin into `directory`, as the workspace's release
/// profile and the configuration say, with `flags` for rustc.
fn compile(arguments: &Arguments, directory: &Path, flags: &[String]) -> Result<Built> {
    let log = directory.with_extension("log");
    let mut log_file = File::create(&log)?;
    // `-vv` also shows what rustc says about a dependency's profile.
    let mut cargo = cargo();
    cargo
        .args(["build", "--bin", "cabin", "--release", "--locked", "-vv"])
        .args(["--color", "never"])
        .args(["--target", &arguments.target, "--target-dir"])
        .arg(directory)
        .envs(arguments.config.overrides())
        .env("CARGO_INCREMENTAL", "0")
        // Set even when empty: it then also keeps other flags out.
        .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\u{1f}"))
        .stderr(Stdio::piped());
    if !flags.is_empty() {
        // The `cc` crate hands rustc's profile flags to a Clang that
        // compiles C, such as ring's. That Clang can be of another LLVM,
        // whose counts do not fit rustc's runtime.
        let name = format!("CFLAGS_{}", arguments.target.replace('-', "_"));
        cargo.env(name, "-fno-profile-generate -fno-profile-use");
    }
    let mut cargo = cargo.spawn().context("running cargo build")?;
    let mut link = None;
    let mut stale = Vec::new();
    for printed in BufReader::new(cargo.stderr.take().expect("a piped stderr")).split(b'\n') {
        let printed = printed?;
        let printed = String::from_utf8_lossy(&printed);
        writeln!(log_file, "{printed}")?;
        if printed.trim_start().starts_with("Running `") {
            if let Some((_, call)) = printed.split_once("--crate-name cabin ")
                && call.contains("--crate-type bin ")
            {
                link = Some(call.trim_end_matches(['`', '\r']).to_owned());
            }
            continue;
        }
        // The rest of such a line, after a description of several lines.
        if printed.contains(" CARGO_PKG_NAME=") {
            continue;
        }
        if printed.contains("hash mismatch") || printed.contains("profile data may be out of date")
        {
            stale.push(printed.trim().to_owned());
        }
        // A build script's output starts with its package in brackets.
        if !printed.starts_with('[') {
            eprintln!("{printed}");
        }
    }
    let status = cargo.wait()?;
    ensure!(
        status.success(),
        "cargo build failed; {} has its output",
        log.display()
    );
    if let Some(first) = stale.first() {
        bail!(
            "the profile does not fit {} function(s): {first}",
            stale.len()
        );
    }
    let link = link.context("cargo build showed no command that links cabin")?;
    for expected in arguments.config.expected_flags() {
        ensure!(link.contains(expected), "expected `{expected}` in: {link}");
    }
    let (_, one_unit) = arguments.config.settings();
    ensure!(
        one_unit || !link.contains("-C codegen-units="),
        "expected the default codegen units in: {link}"
    );
    Ok(Built {
        binary: directory
            .join(&arguments.target)
            .join("release")
            .join(BINARY),
        link,
    })
}

/// The `llvm-profdata` of the toolchain that compiles Cabin, installed if
/// it is missing. Another LLVM's can write a format that this one cannot
/// read.
fn profdata() -> Result<PathBuf> {
    let sysroot = output("rustc", &["--print", "sysroot"])?;
    let version = rustc()?;
    let host = version
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .context("rustc -vV names no host")?;
    let tool = Path::new(sysroot.trim_end())
        .join("lib/rustlib")
        .join(host)
        .join("bin")
        .join(format!("llvm-profdata{}", std::env::consts::EXE_SUFFIX));
    if !tool.exists() {
        output("rustup", &["component", "add", "llvm-tools"])?;
    }
    Ok(tool)
}

/// Cargo without the caller's compiler and settings for the release, and
/// without what the `cargo run` of this program said about its package:
/// build scripts run again when one of those variables changes, and
/// Windows could not replace the `cargo perf evaluate` above this.
fn cargo() -> Command {
    let mut cargo = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    for (name, _) in std::env::vars_os() {
        let shown = name.to_string_lossy();
        if [
            "CARGO_PROFILE_RELEASE_",
            "CFLAGS",
            "RUSTC",
            "CARGO_PKG_",
            "CARGO_MANIFEST_",
        ]
        .iter()
        .any(|prefix| shown.starts_with(prefix))
        {
            cargo.env_remove(&name);
        }
    }
    cargo
}

/// The commit that a build here is of.
///
/// # Errors
/// Returns a failure of Git.
pub fn source() -> Result<String> {
    Ok(output("git", &["rev-parse", "HEAD"])?.trim().to_owned())
}

/// What the compiler of a build here says about itself.
///
/// # Errors
/// Returns a failure of rustc.
pub fn rustc() -> Result<String> {
    output("rustc", &["-vV"])
}

fn output(program: impl AsRef<std::ffi::OsStr>, arguments: &[&str]) -> Result<String> {
    let program = program.as_ref();
    let name = program.display();
    let output = Command::new(program)
        .args(arguments)
        .output()
        .with_context(|| format!("running {name}"))?;
    ensure!(
        output.status.success(),
        "{name} {}: {}",
        arguments.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

/// The SHA-256 of `bytes` in lowercase hexadecimal.
#[must_use]
pub fn digest(bytes: &[u8]) -> String {
    use fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// Every file below `directory`, sorted.
fn files(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in ignore::WalkBuilder::new(directory)
        .standard_filters(false)
        .sort_by_file_name(Ord::cmp)
        .build()
    {
        let entry = entry?;
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            found.push(entry.into_path());
        }
    }
    Ok(found)
}

fn size(directory: &Path) -> Result<u64> {
    files(directory)?
        .iter()
        .map(|path| Ok(fs::metadata(path)?.len()))
        .sum()
}

/// The high-water mark of the largest process that this one waited for.
#[cfg(unix)]
fn peak_rss() -> Option<u64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `getrusage` only writes the struct it is handed.
    let status = unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, usage.as_mut_ptr()) };
    // SAFETY: a zero return means the kernel filled the struct.
    let usage = (status == 0).then(|| unsafe { usage.assume_init() })?;
    // Bytes on Apple platforms and KiB elsewhere.
    let unit = if cfg!(target_vendor = "apple") {
        1
    } else {
        1024
    };
    Some(u64::try_from(usage.ru_maxrss).ok()? * unit)
}

#[cfg(not(unix))]
fn peak_rss() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_name_their_configurations() {
        for (config, label) in Config::ALL.into_iter().zip(["a", "b", "c", "d", "e", "f"]) {
            assert_eq!(config.to_string(), label);
            assert_eq!(label.parse::<Config>().unwrap(), config);
        }
        for unknown in ["", "A", "g", "ab"] {
            assert!(unknown.parse::<Config>().is_err(), "{unknown}");
        }
    }

    #[test]
    fn a_function_counts_as_trained_when_one_of_its_blocks_ran() {
        let shown = "Counters:\n  _RNvC14cabin_resolver3run:\n    Hash: 0x10\n    Counters: 2\n    \
                     Block counts: [0, 20]\n  cgu.1;_RNvC14cabin_resolver4idle:\n    Hash: 0x11\n    \
                     Counters: 1\n    Block counts: [0]\nTotal functions: 2\n";
        assert_eq!(
            counted(shown),
            [
                ("_RNvC14cabin_resolver3run", true),
                ("cgu.1;_RNvC14cabin_resolver4idle", false),
            ]
        );
        assert!(names("_RNvC14cabin_resolver3run", "cabin_resolver"));
        assert!(!names("_RNvC11cabin_build3run", "cabin_resolver"));
        assert!(!names("_RNvC18cabin_build_script3run", "cabin_build"));
    }
}
