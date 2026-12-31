//! Benchmark inputs and work planning for `cargo perf`. Criterion
//! micro-benchmarks share the fixtures.

use std::ops::Range;

use vstd::prelude::*;

pub mod fixture;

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

}
