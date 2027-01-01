//! Which release build a target gets, from what two runs showed.
//!
//! Candidates are the configurations of `xtask_dist::build::Config` in
//! their order, the simplest first: 0 is the present build, 1 and 2 have
//! no profile, and 3 to 5 are 0 to 2 with one.

use vstd::prelude::*;

verus! {

pub const CANDIDATES: usize = 6;

/// How many candidates have no profile.
pub const PLAIN: usize = 3;

/// What one run of all its candidates showed.
#[derive(Debug)]
pub struct Evidence {
    /// The candidate passed every check and gains enough on the present
    /// build.
    pub qualifies: [bool; CANDIDATES],
    /// `beats[x][y]`: `x` is faster than `y` by enough to be worth more
    /// cost.
    pub beats: [[bool; CANDIDATES]; CANDIDATES],
    /// Where each candidate regressed: a scenario and a metric.
    pub regressed: [Vec<String>; CANDIDATES],
}

/// Whether `names` holds `name`.
pub open spec fn holds(names: Seq<String>, name: Seq<char>) -> bool {
    exists|i: int| 0 <= i < names.len() && #[trigger] names[i]@ == name
}

/// The names that both lists hold.
fn shared(first: &[String], second: &[String]) -> (both: Vec<String>)
    ensures
        forall|name: Seq<char>| #[trigger] holds(both@, name)
            <==> holds(first@, name) && holds(second@, name),
{
    let mut both: Vec<String> = Vec::new();
    for name in seen: first
        invariant
            forall|name: Seq<char>| #[trigger] holds(both@, name)
                <==> holds(first@.take(seen.index@), name) && holds(second@, name),
    {
        let twice = second.contains(name);
        proof {
            let read = first@.take(seen.index@);
            assert(first@.take(seen.index@ + 1) =~= read.push(*name));
            assert(twice == holds(second@, name@));
            lemma_holds_push(read, *name);
            lemma_holds_push(both@, *name);
        }
        if twice {
            both.push(name.clone());
        }
    }
    assert(first@.take(first@.len() as int) =~= first@);
    both
}

proof fn lemma_holds_push(names: Seq<String>, last: String)
    ensures
        forall|name: Seq<char>| #[trigger] holds(names.push(last), name)
            == (holds(names, name) || last@ == name),
{
    let all = names.push(last);
    assert(all[names.len() as int] == last);
    assert(forall|i: int| 0 <= i < names.len() ==> all[i] == #[trigger] names[i]);
}

/// What one run showed of one candidate.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy)]
pub struct Checks {
    /// The run sampled enough to decide, unlike a smoke run.
    pub is_full_run: bool,
    /// It saves enough of the present build's time, and more than noise.
    pub is_faster: bool,
    pub is_affordable: bool,
    /// It passes each scenario that the present build passes.
    pub is_complete: bool,
    /// It does what the present build does.
    pub is_equivalent: bool,
}

impl Checks {
    pub fn qualify(self) -> (qualifies: bool)
        ensures
            qualifies <==> self.is_full_run && self.is_faster && self.is_affordable
                && self.is_complete && self.is_equivalent,
    {
        self.is_full_run && self.is_faster && self.is_affordable && self.is_complete
            && self.is_equivalent
    }
}

/// Whether a release can afford a candidate: an archive at most a quarter
/// larger than the present one, made in at most 45 minutes.
pub fn is_affordable(archive_bytes: u64, present_bytes: u64, build_seconds: u64) -> (affordable: bool)
    ensures
        affordable == (archive_bytes * 4 <= present_bytes * 5 && build_seconds <= 45 * 60),
{
    u128::from(archive_bytes) * 4 <= u128::from(present_bytes) * 5 && build_seconds <= 45 * 60
}

impl Evidence {
    /// Whether candidate `x` earns its cost: it qualifies, beats each
    /// simpler one that does, and with a profile beats the same build
    /// without one.
    pub open spec fn earns(self, x: int) -> bool {
        &&& self.qualifies[x]
        &&& forall|y: int| 0 < y < x && #[trigger] self.qualifies[y] ==> self.beats[x]@[y]
        &&& x >= PLAIN ==> self.beats[x]@[x - PLAIN]
    }

    /// Whether `x` is the last candidate that earns its cost, or the
    /// present build when none does.
    pub open spec fn selects(self, x: int) -> bool {
        &&& 0 <= x < CANDIDATES
        &&& x > 0 ==> self.earns(x)
        &&& forall|y: int| x < y < CANDIDATES ==> !#[trigger] self.earns(y)
    }

    fn earned(&self, x: usize) -> (earned: bool)
        requires
            x < CANDIDATES,
        ensures
            earned == self.earns(x as int),
    {
        if !self.qualifies[x] || (x >= PLAIN && !self.beats[x][x - PLAIN]) {
            return false;
        }
        let mut y = 1;
        while y < x
            invariant
                0 < y,
                x < CANDIDATES,
                forall|z: int| 0 < z < y && z < x && #[trigger] self.qualifies[z]
                    ==> self.beats[x as int]@[z],
            decreases x - y,
        {
            if self.qualifies[y] && !self.beats[x][y] {
                return false;
            }
            y += 1;
        }
        true
    }

    /// The build to ship. It beats every simpler one that qualifies, and
    /// no costlier one earns its cost.
    pub fn select(&self) -> (selected: usize)
        ensures
            self.selects(selected as int),
    {
        let mut x = CANDIDATES - 1;
        while x > 0
            invariant
                x < CANDIDATES,
                forall|y: int| x < y < CANDIDATES ==> !#[trigger] self.earns(y),
            decreases x,
        {
            if self.earned(x) {
                return x;
            }
            x -= 1;
        }
        0
    }

    /// The candidates to measure again in a fresh job: each that
    /// qualifies, as any of them can win there, and the builds without a
    /// profile that they must beat. None when nothing qualifies.
    pub fn finalists(&self) -> (again: [bool; CANDIDATES])
        ensures
            forall|x: int| 0 <= x < CANDIDATES ==> #[trigger] again[x]
                == ((exists|y: int| 0 <= y < CANDIDATES && #[trigger] self.qualifies[y])
                && (x < PLAIN || self.qualifies[x])),
    {
        let mut any = false;
        let mut x = 0;
        while x < CANDIDATES
            invariant
                x <= CANDIDATES,
                any == exists|y: int| 0 <= y < x && #[trigger] self.qualifies[y],
            decreases CANDIDATES - x,
        {
            any = any || self.qualifies[x];
            x += 1;
        }
        let mut again = [false; CANDIDATES];
        for x in 0..CANDIDATES
            invariant
                forall|y: int| 0 <= y < CANDIDATES ==> #[trigger] again[y] == (y < x && any && (y
                    < PLAIN || self.qualifies[y])),
        {
            again[x] = any && (x < PLAIN || self.qualifies[x]);
        }
        again
    }

    /// What both runs showed. A regression that both found rules its
    /// candidate out, so [`Self::select`] does not take it.
    #[must_use]
    pub fn and(mut self, other: &Self) -> (both: Self)
        ensures
            forall|x: int, name: Seq<char>| 0 <= x < CANDIDATES ==>
                (#[trigger] holds(both.regressed[x]@, name)
                <==> holds(self.regressed[x]@, name) && holds(other.regressed[x]@, name)),
            forall|x: int| 0 <= x < CANDIDATES ==> #[trigger] both.qualifies[x]
                == (self.qualifies[x] && other.qualifies[x] && both.regressed[x]@.len() == 0),
            forall|x: int, y: int| 0 <= x < CANDIDATES && 0 <= y < CANDIDATES ==>
                #[trigger] both.beats[x]@[y] == (self.beats[x]@[y] && other.beats[x]@[y]),
    {
        let ghost first = self;
        for x in 0..CANDIDATES
            invariant
                forall|i: int| x <= i < CANDIDATES ==> #[trigger] self.regressed[i]
                    == first.regressed[i],
                forall|i: int, name: Seq<char>| 0 <= i < x ==>
                    (#[trigger] holds(self.regressed[i]@, name)
                    <==> holds(first.regressed[i]@, name) && holds(other.regressed[i]@, name)),
                forall|i: int| x <= i < CANDIDATES ==> #[trigger] self.qualifies[i]
                    == first.qualifies[i],
                forall|i: int| 0 <= i < x ==> #[trigger] self.qualifies[i]
                    == (first.qualifies[i] && other.qualifies[i] && self.regressed[i]@.len() == 0),
                forall|i: int, j: int| 0 <= i < CANDIDATES && 0 <= j < CANDIDATES ==>
                    #[trigger] self.beats[i]@[j] == (first.beats[i]@[j] && (i >= x || other.beats[i]@[j])),
        {
            let twice = shared(&self.regressed[x], &other.regressed[x]);
            self.qualifies[x] = self.qualifies[x] && other.qualifies[x] && twice.is_empty();
            self.regressed[x] = twice;
            let mut row = self.beats[x];
            for y in 0..CANDIDATES
                invariant
                    x < CANDIDATES,
                    forall|j: int| 0 <= j < CANDIDATES ==> #[trigger] row@[j]
                        == (self.beats[x as int]@[j] && (j >= y || other.beats[x as int]@[j])),
            {
                row[y] = self.beats[x][y] && other.beats[x][y];
            }
            self.beats[x] = row;
        }
        self
    }
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;

    /// Evidence with these candidates qualified and these pairs beaten.
    fn evidence(qualified: &[usize], beaten: &[(usize, usize)]) -> Evidence {
        let mut evidence = Evidence {
            qualifies: [false; CANDIDATES],
            beats: [[false; CANDIDATES]; CANDIDATES],
            regressed: Default::default(),
        };
        for &x in qualified {
            evidence.qualifies[x] = true;
            evidence.beats[x][0] = true;
        }
        for &(x, y) in beaten {
            evidence.beats[x][y] = true;
        }
        evidence
    }

    #[test]
    fn a_costlier_build_is_taken_only_for_a_gain_on_the_simpler_ones() {
        assert_eq!(evidence(&[], &[]).select(), 0);
        // Fat LTO that does not beat the thin one it ties with.
        assert_eq!(evidence(&[1, 2], &[]).select(), 1);
        assert_eq!(evidence(&[1, 2], &[(2, 1)]).select(), 2);
        // A profile that helps the plain build, yet not past one unit.
        assert_eq!(evidence(&[1, 3], &[]).select(), 1);
        // A profile must beat its own build without one, which here did
        // not qualify and so is not among the simpler ones to beat.
        assert_eq!(evidence(&[5], &[]).select(), 0);
        assert_eq!(evidence(&[5], &[(5, 2)]).select(), 5);
    }

    #[test]
    fn a_fresh_job_repeats_whatever_could_win_there() {
        let again = |evidence: Evidence| {
            let finalists = evidence.finalists();
            (0..CANDIDATES)
                .filter(|&x| finalists[x])
                .collect::<Vec<_>>()
        };
        assert!(again(evidence(&[], &[])).is_empty());
        assert_eq!(again(evidence(&[1], &[])), [0, 1, 2]);
        let profiled = evidence(&[1, 3, 4], &[(4, 1), (4, 3)]);
        assert_eq!(again(profiled), [0, 1, 2, 3, 4]);
        assert_eq!(again(evidence(&[5], &[(5, 2)])), [0, 1, 2, 5]);
    }

    #[test]
    fn a_release_affords_a_quarter_more_and_45_minutes() {
        assert!(is_affordable(1250, 1000, 2700));
        assert!(!is_affordable(1251, 1000, 2700));
        assert!(!is_affordable(1250, 1000, 2701));
        assert!(!is_affordable(u64::MAX, 1000, 0));
    }

    #[test]
    fn a_choice_needs_both_runs() {
        let screen = || evidence(&[1, 4], &[(4, 1)]);
        let both = |confirm: &Evidence| screen().and(confirm).select();
        assert_eq!(both(&screen()), 4);
        assert_eq!(both(&evidence(&[1, 4], &[])), 1);
        assert_eq!(both(&evidence(&[4], &[(4, 1)])), 4);
        assert_eq!(both(&evidence(&[], &[])), 0);
        let regressing = |names: &[&str]| {
            let mut evidence = screen();
            evidence.regressed[4] = names.iter().map(ToString::to_string).collect();
            evidence
        };
        let first = || regressing(&["x wall", "y wall"]);
        let both = first().and(&regressing(&["y peak_rss", "x wall"]));
        assert_eq!(both.regressed[4], ["x wall"]);
        assert_eq!(both.select(), 1);
        assert_eq!(first().and(&regressing(&["y peak_rss"])).select(), 4);
    }
}
