//! Benchmark inputs, work planning and the choice of a release build for
//! `cargo perf`. Criterion micro-benchmarks share the fixtures.

use std::ops::Range;

use vstd::prelude::*;

pub mod fixture;
pub mod selection;

verus! {

/// One slot per binary, with a common decimal width that fits every slot.
/// Verus cannot check decimal formatting or path joins. The harness relies
/// on zero padding to keep these indices distinct and equally long under a
/// common parent. `work_paths_are_distinct_and_equal_in_length` tests this.
pub fn work_slots(count: usize) -> (plan: (Range<usize>, usize))
    ensures
        plan.0.start == 0,
        plan.0.end == count,
        1 <= plan.1,
        count < vstd::arithmetic::power::pow(10, plan.1 as nat),
{
    let mut width = 1usize;
    let mut limit = 10u128;
    proof { vstd::arithmetic::power::lemma_pow1(10); }
    while limit <= count as u128
        invariant
            1 <= width < limit,
            limit == vstd::arithmetic::power::pow(10, width as nat),
        decreases usize::MAX - width,
    {
        proof { reveal(vstd::arithmetic::power::pow); }
        width += 1;
        limit *= 10;
    }
    (0..count, width)
}

/// The groups a scenario belongs to, or those a run asks for.
#[derive(Debug, Clone, Copy, Default)]
pub struct Groups {
    /// The quick subset.
    pub smoke: bool,
    /// Needs the real foundation ports, staged from the network on first
    /// use.
    pub ports: bool,
    /// Needs a toolchain that a supported host may lack.  Without one the
    /// scenario fails its check.
    pub opt_in: bool,
}

impl Groups {
    /// Whether a run for these groups takes a scenario of `scenario`: one
    /// that needs more than a plain host only on request, and with
    /// `smoke` nothing outside that group.
    pub fn take(self, scenario: Groups) -> (taken: bool)
        ensures
            taken ==> (scenario.ports ==> self.ports) && (scenario.opt_in ==> self.opt_in),
            taken ==> (self.smoke ==> scenario.smoke),
            !taken ==> scenario.ports && !self.ports || scenario.opt_in && !self.opt_in
                || self.smoke && !scenario.smoke,
    {
        (scenario.smoke || !self.smoke) && (self.ports || !scenario.ports)
            && (self.opt_in || !scenario.opt_in)
    }
}

/// The files of a build, counted after a run.
#[derive(Debug, Clone, Copy)]
pub struct Seen {
    /// Compiles in the plan.
    pub planned: usize,
    /// Those among them whose object exists.
    pub objects: usize,
    /// Objects that Ninja compiled in this run.
    pub compiled: usize,
    /// Other files that it wrote in this run.
    pub others: usize,
    /// Syntax checks that Ninja's log names, of this run or an earlier one.
    pub checks: usize,
    /// Other files that the log names.
    pub unchecked: usize,
}

/// What a scenario expects a build to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    /// Nothing, with a plan of exactly this many compiles, whose objects
    /// all exist.
    Idle(usize),
    /// Nothing, after exactly this many syntax checks and no other work.
    Checked(usize),
    /// Compile exactly `compiles` objects and write exactly `others` other
    /// files, with a plan as for `Idle`.
    Rebuilds { planned: usize, compiles: usize, others: usize },
}

impl Work {
    /// Whether `seen` shows this work: nothing missing and nothing more.
    pub fn is_shown(self, seen: Seen) -> (shown: bool)
        ensures
            shown == match self {
                Work::Idle(compiles) => seen.planned == compiles && seen.objects == compiles
                    && seen.compiled + seen.others == 0,
                Work::Checked(checks) => seen.checks == checks && seen.unchecked == 0
                    && seen.compiled + seen.others == 0,
                Work::Rebuilds { planned, compiles, others } => seen.planned == planned
                    && seen.compiled == compiles && seen.others == others
                    && seen.objects == seen.planned,
            },
            shown && !(self is Checked) ==> seen.objects == seen.planned,
    {
        let idle = seen.compiled == 0 && seen.others == 0;
        let built = seen.objects == seen.planned;
        match self {
            Work::Idle(compiles) => idle && built && seen.planned == compiles,
            Work::Checked(checks) => idle && seen.checks == checks && seen.unchecked == 0,
            Work::Rebuilds { planned, compiles, others } => built && seen.planned == planned
                && seen.compiled == compiles && seen.others == others,
        }
    }
}

/// What a correct run of the scenario does, checked once on an
/// untimed run so a fast-but-wrong result is never reported.
#[verifier::allow(autoderive_clone_without_spec)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expect {
    /// Exit status 0.
    Success,
    /// Exit status 0 and Ninja ran no action.
    NoActions,
    /// Exit status 0 and exactly this work.
    Work(Work),
    /// Exit status 0 and Ninja compiled exactly this many objects.
    Compiles(usize),
    /// Exit status 0 and Ninja compiled at least one object.
    Builds,
    /// Exit status 0 and `cabin.lock` lists exactly this many packages.
    Locks(usize),
    /// Exit status 0 and the command printed exactly this many resolved
    /// packages, each on an indented line.
    Prints(usize),
    /// Exit status 0 and this directory holds exactly this many entries,
    /// the lock files of a cache (a directory under `cache/`) aside.
    Entries(String, usize),
    /// Exit status 0, Ninja ran no action, and the `JUnit` report at
    /// this path lists exactly this many test cases.
    TestCases(String, usize),
    /// Exit status 0, `removed` no longer exists, and `kept` still does.
    Collects { removed: String, kept: String },
    /// A failure whose message contains this.
    Fails(&'static str),
}

impl Expect {
    /// A signal or a panic is no diagnosed failure, which exits with 1.
    pub fn exit_code(&self) -> (code: i32)
        ensures
            code == if self is Fails { 1int } else { 0 },
    {
        match self {
            Self::Fails(_) => 1,
            _ => 0,
        }
    }
}

}
