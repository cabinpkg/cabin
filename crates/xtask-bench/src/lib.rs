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

}
