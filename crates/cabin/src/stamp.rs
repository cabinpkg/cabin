//! The internal `cabin stamp`, `cabin recreate`, `cabin discard`,
//! `cabin depfile`, `cabin gcc-depfile`, `cabin capture`, and
//! `cabin collate-modules` commands - shell-free Ninja plumbing.
//!
//! A `cabin check` syntax-only compile (`-fsyntax-only` / `/Zs`) produces
//! no object, so Ninja needs a witness file to track the edge
//! incrementally.  The generated syntax-check rule therefore runs the
//! compiler through `cabin stamp <file> -- <argv…>`, which spawns the
//! compiler directly - no shell, so build paths containing `&` / `|` /
//! `()` / `$` need no metacharacter escaping - and writes the witness
//! only on a zero exit.
//!
//! The archive rule runs the archiver through `cabin recreate <archive> --
//! <argv…>`, which removes the archive before spawning the archiver so `ar`
//! never updates the previous build's archive in place.  So does a compile
//! that can write an interface beside its object.  A link or an assembly runs
//! through `cabin discard <file> -- <argv…>`, which leaves the file for the
//! command.
//!
//! None of these commands leaves its file behind after a failure, so Ninja
//! runs the step again even if the flags of its last success are back.
//!
//! A compile whose depfile Ninja's parser would misread (see
//! `cabin_ninja::writer`) runs through `cabin depfile <depfile> -- <argv…>`,
//! which prints the depfile's prerequisites in the line format of
//! Ninja's `deps = msvc` after the compiler succeeds. Other depfiles
//! run through `cabin gcc-depfile` to catch unanticipated delimiters.
//! On Unix both guard against a parent traversal Ninja would resolve
//! differently from the compiler.
//!
//! `clang-scan-deps` prints the report of a C++ module scan, which
//! `cabin capture <file> -- <argv…>` writes to the file Ninja waits
//! for.  `cabin collate-modules <request>` then turns a target's
//! reports into its compiles' order (`cabin_ninja::collate_modules`).
//!
//! All of them are dispatched in [`crate::run`] *before* clap, so they stay out
//! of the user-facing command surface entirely: they never appear in
//! `--help`, `--list`, shell completions, or man pages, and so need no
//! special-case filtering in any of them.

use std::ffi::OsString;
use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, ExitStatus};

use anyhow::anyhow;
use cabin_core::ColorChoice;
use cabin_ninja::depfile::ccache_setting;
use clap::Parser;
use vstd::prelude::*;

verus! {

/// The exit code that tells Ninja how a command ended.  `code` is `None`
/// after a signal, or if the command did not start or its output was lost.
/// Ninja keeps the result, as these helpers do, only if it is 0.
fn reported(code: Option<i32>) -> (reported: u8)
    ensures
        reported == 0 <==> code == Some(0i32),
        code matches Some(number) ==> 0 <= number <= u8::MAX ==> reported == number,
{
    match code {
        Some(code) => u8::try_from(code).unwrap_or(1),
        None => 1,
    }
}

/// Whether to wait until all processes have closed the streams.  The file of
/// these commands is one that a compiler driver has others write, which can
/// go on after it was killed.  `depfile` also has to end the last line.
fn waits_for_all(verb: &str) -> (waits: bool)
    ensures
        waits == (verb@ == "recreate"@ || verb@ == "discard"@ || verb@ == "depfile"@),
{
    verb == "recreate" || verb == "discard" || verb == "depfile"
}

} // verus!

/// The `argv[1]` tokens that select the internal commands.
const STAMP: &str = "stamp";
const RECREATE: &str = "recreate";
const DISCARD: &str = "discard";
const DEPFILE: &str = "depfile";
const GCC_DEPFILE: &str = "gcc-depfile";
const CAPTURE: &str = "capture";
const COLLATE: &str = "collate-modules";

/// If this process was invoked as one of the internal commands, run
/// that command and return its exit code; otherwise return `None` so
/// normal CLI parsing proceeds. `argv` is the full process argument
/// vector, including `argv[0]`.
pub(crate) fn dispatch(argv: &[OsString]) -> Option<ExitCode> {
    let Some(verb @ (STAMP | RECREATE | DISCARD | DEPFILE | GCC_DEPFILE | CAPTURE | COLLATE)) =
        argv.get(1).and_then(|first| first.to_str())
    else {
        return None;
    };
    let operands = &argv[2..];
    if verb == COLLATE {
        let request = operands.first().map_or_default(PathBuf::from);
        return Some(match cabin_ninja::collate_modules(&request) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                crate::error_rendering::render_error(&err.into(), ColorChoice::Never);
                ExitCode::FAILURE
            }
        });
    }
    // Parse with a synthetic program name so any usage / error text reads
    // as `cabin stamp …` (and so on) rather than the bare binary path.
    let program_name = OsString::from(format!("cabin {verb}"));
    let parsed = match StampArgs::try_parse_from(
        std::iter::once(program_name).chain(operands.iter().cloned()),
    ) {
        Ok(parsed) => parsed,
        Err(err) => crate::exit_clap_error(&err, argv),
    };
    Some(match execute(verb, &parsed) {
        Ok(code) => code,
        // These commands are Ninja-invoked plumbing; route genuine failures
        // through the same diagnostic channel as the rest of the CLI
        // (never a bare `eprintln!`).  Color is off because Ninja captures
        // the output.
        Err(err) => {
            crate::error_rendering::render_error(&err, ColorChoice::Never);
            ExitCode::FAILURE
        }
    })
}

/// `cabin stamp <FILE> -- <COMMAND>…`: run `COMMAND`; on a zero exit,
/// create the witness `FILE`.  `cabin recreate <FILE> -- <COMMAND>…`:
/// remove `FILE`, then run `COMMAND`, which writes it from scratch.
/// `cabin discard <FILE> -- <COMMAND>…`: run `COMMAND`, which writes `FILE`.
/// `cabin depfile <FILE> -- <COMMAND>…`: run `COMMAND`; on a zero exit,
/// print the prerequisites of the depfile `FILE` it wrote.
/// `cabin gcc-depfile` instead leaves `FILE` for Ninja to read, replacing
/// it with a missing prerequisite if Ninja could misread a path.
/// On Unix both helpers use that missing prerequisite if they cannot
/// confirm that Ninja resolves a parent traversal as the compiler did.
/// `cabin capture <FILE> -- <COMMAND>…`: run `COMMAND`, writing what it
/// prints to its standard output to `FILE`.
///
/// Each removes `FILE` if `COMMAND` fails.
#[derive(Parser)]
struct StampArgs {
    /// Witness file to create (`stamp`), output of the command (`recreate`,
    /// `discard`), depfile to report or guard, or output to write (`capture`).
    #[arg(value_name = "FILE")]
    file: PathBuf,

    /// The command to run, taken verbatim from after `--`.
    #[arg(
        last = true,
        allow_hyphen_values = true,
        required = true,
        value_name = "ARGV"
    )]
    command: Vec<String>,
}

/// Run `args.command` and, on a zero exit, create `args.file` for
/// `stamp` or report it for `depfile`.  `recreate` and both depfile
/// helpers remove `args.file` first, and all remove it after a failure.
///
/// Write the witness only on success so Ninja retries a failed check.
/// The compiler's diagnostics reach Ninja directly or through the
/// depfile helper. Propagate a command failure without an additional
/// diagnostic and render only Cabin's own errors.
fn execute(verb: &str, args: &StampArgs) -> anyhow::Result<ExitCode> {
    let Some((program, rest)) = args.command.split_first() else {
        // `required = true` already makes clap reject an empty argv; this
        // is defensive only.
        anyhow::bail!("cabin {verb}: missing command after `--`");
    };
    // A cache hit may omit the depfile. Never reuse one left by an earlier run.
    if matches!(verb, RECREATE | DEPFILE | GCC_DEPFILE)
        && let Err(err) = std::fs::remove_file(&args.file)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        anyhow::bail!(
            "cabin {verb}: failed to remove {}: {err}",
            args.file.display()
        );
    }
    let mut command = std::process::Command::new(program);
    command.args(rest);
    if let Some([set, removed]) = ccache_setting(args.file.as_os_str().as_encoded_bytes(), rest) {
        command.env(set, "1").env_remove(removed);
    }
    if verb == CAPTURE {
        let file = std::fs::File::create(&args.file).map_err(|err| {
            anyhow!(
                "cabin capture: failed to write {}: {err}",
                args.file.display()
            )
        })?;
        command.stdout(file);
    }
    let status = if waits_for_all(verb) {
        run_forwarded(command)
    } else {
        command.status()
    };
    let code = reported(status.as_ref().ok().and_then(ExitStatus::code));
    if code != 0
        && let Err(error) = std::fs::remove_file(&args.file)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        let file = args.file.display();
        let error = anyhow!(
            "cannot remove `{file}` after a failed command: {error}; if the command changed it, delete it before the next build"
        );
        crate::error_rendering::render_error(&error, ColorChoice::Never);
    }
    status.map_err(|err| anyhow!("cabin {verb}: failed to run {program}: {err}"))?;
    if code == 0 {
        match verb {
            STAMP => std::fs::write(&args.file, []).map_err(|err| {
                anyhow!(
                    "cabin stamp: failed to write {}: {err}",
                    args.file.display()
                )
            })?,
            DEPFILE | GCC_DEPFILE => finish_depfile(verb, &args.file)?,
            _ => {}
        }
    }
    Ok(ExitCode::from(code))
}

/// Ninja merges both streams. Keep their order and terminate any
/// partial line so the first dependency starts at the left margin.
///
/// Like Ninja, wait until all processes have closed the streams: what a
/// killed compiler driver started can still write its output.
fn run_forwarded(mut command: std::process::Command) -> std::io::Result<ExitStatus> {
    let (read, write) = std::io::pipe()?;
    command.stdout(write.try_clone()?).stderr(write);
    let mut child = command.spawn()?;
    // Release our writers so the pipe closes when the compiler exits.
    drop(command);
    let mut output = std::io::stdout().lock();
    let forwarded = std::io::BufReader::new(read)
        .split(b'\n')
        .try_for_each(|line| {
            output.write_all(&line?)?;
            output.write_all(b"\n")
        });
    let status = child.wait()?;
    forwarded?;
    Ok(status)
}

/// Ninja either reads the file directly or takes paths from stdout.
fn finish_depfile(verb: &str, depfile: &Path) -> anyhow::Result<()> {
    let content = match std::fs::read(depfile) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => {
            return Err(anyhow!(
                "cabin {verb}: failed to read {}: {err}",
                depfile.display()
            ));
        }
    };
    if verb == GCC_DEPFILE {
        if let Some(fallback) = cabin_ninja::depfile::gcc_depfile_fallback(&content) {
            cabin_fs::write_atomic(depfile, fallback).map_err(|err| {
                anyhow!("cabin {verb}: failed to write {}: {err}", depfile.display())
            })?;
        }
        return Ok(());
    }
    let report = cabin_ninja::msvc_deps_report(&content);
    std::io::stdout().write_all(&report).map_err(|err| {
        anyhow!(
            "cabin depfile: failed to report {}: {err}",
            depfile.display()
        )
    })
}
