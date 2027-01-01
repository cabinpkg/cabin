//! How much faster one binary is than another: the score that chooses a
//! release build, and its uncertainty.

use serde::{Deserialize, Serialize};

use crate::report::{self, Results, ScenarioResult, Stats};

/// The scored scenarios. Each group counts a quarter and each scenario
/// the same within its group. Every one is work that Cabin does itself on
/// inputs of a realistic size, without a network or a compile. None
/// repeats another for the other language; C and C++ take turns instead.
pub const GROUPS: [(&str, &[&str]); 4] = [
    (
        "resolution",
        &["resolve/wide", "resolve/deep", "resolve/locked-wide"],
    ),
    (
        "inspection",
        &["inspect/metadata-c", "workspace/metadata", "workspace/tree"],
    ),
    (
        "no-op",
        &[
            "build/noop-cxx",
            "check/noop-c",
            "workspace/build-noop",
            "workspace/build-noop-selected",
        ],
    ),
    (
        "artifacts",
        &[
            "artifact/fetch-warm",
            "artifact/fetch-cold",
            "package/package-cxx",
            "package/vendor",
        ],
    ),
];

/// Scenarios that are measured, and can rule a build out, but not scored.
pub const GUARDS: [(&str, &[&str]); 4] = [
    (
        "other commands",
        &[
            "startup/version",
            "inspect/metadata-cxx",
            "build/noop-c",
            "check/noop-cxx",
            "package/package-c",
            "resolve/update-wide",
            "index/http-wide",
            "gc/new-day-cxx",
        ],
    ),
    ("failure", &["resolve/conflict"]),
    (
        "mostly the compiler",
        &[
            "build/touch-source-cxx",
            "workspace/touch-public-header",
            "build/clean-c",
            "build/clean-cxx",
        ],
    ),
    ("simulated network", &["index/rtt-wide"]),
];

/// A candidate's time as a share of the baseline's: below 1 is faster.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Ratio {
    pub share: f64,
    /// The 99% interval of a paired bootstrap over the rounds.
    pub low: f64,
    pub high: f64,
}

impl Ratio {
    /// Whether the candidate takes at most `share` of the baseline's time,
    /// and the gain exceeds the noise. Verus has no arithmetic of floating
    /// point; `a_gain_within_the_noise_does_not_count` tests both limits.
    pub fn is_within(self, share: f64) -> bool {
        self.share <= share && self.high < 1.0
    }
}

// A debug build of the tests takes long over each one.
const REPLICATES: usize = if cfg!(test) { 200 } else { 2000 };

/// The geometric mean over the groups of each group's geometric mean of
/// the scenarios' ratios of medians. `None` when either side lacks a
/// scored scenario.
pub fn compare(baseline: &Results, candidate: &Results) -> Option<Ratio> {
    let groups: Vec<Vec<Pair>> = GROUPS
        .iter()
        .map(|(_, names)| {
            names
                .iter()
                .map(|name| Pair::of(baseline, candidate, name))
                .collect()
        })
        .collect::<Option<_>>()?;
    let share = geometric_mean(
        groups
            .iter()
            .map(|group| geometric_mean(group.iter().map(|pair| pair.ratio))),
    );
    // Both sides of a round shared the machine's load, so a replicate
    // draws whole rounds, with a seed of its own for every scenario.
    let mut random = Random(0x0CAB_1A90);
    let mut replicates: Vec<f64> =
        (0..REPLICATES)
            .map(|_| {
                geometric_mean(groups.iter().map(|group| {
                    geometric_mean(group.iter().map(|pair| pair.replicate(&mut random)))
                }))
            })
            .collect();
    replicates.sort_by(f64::total_cmp);
    Some(Ratio {
        share,
        low: replicates[REPLICATES / 200],
        high: replicates[REPLICATES - 1 - REPLICATES / 200],
    })
}

/// Each group's ratio, and the mean milliseconds that a command of it
/// saves.
pub fn by_group(baseline: &Results, candidate: &Results) -> Option<Vec<(String, f64, f64)>> {
    GROUPS
        .iter()
        .map(|(group, names)| {
            let pairs: Vec<Pair> = names
                .iter()
                .map(|name| Pair::of(baseline, candidate, name))
                .collect::<Option<_>>()?;
            #[allow(clippy::cast_precision_loss)]
            let saved = pairs.iter().map(|pair| pair.saved_ms).sum::<f64>() / pairs.len() as f64;
            let ratio = geometric_mean(pairs.iter().map(|pair| pair.ratio));
            Some(((*group).to_owned(), ratio, saved))
        })
        .collect()
}

/// One scenario's wall times on both sides.
struct Pair<'a> {
    ratio: f64,
    saved_ms: f64,
    /// The runs of each round's two blocks.
    rounds: Vec<(&'a [f64], &'a [f64])>,
}

impl<'a> Pair<'a> {
    fn of(baseline: &'a Results, candidate: &'a Results, name: &str) -> Option<Self> {
        let (b, c) = (valid(baseline, name)?, valid(candidate, name)?);
        let b_median = Stats::of(&b.samples.wall_s)?.median;
        let c_median = Stats::of(&c.samples.wall_s)?.median;
        // Blocks of differing layouts did not take turns.
        if b.blocks != c.blocks {
            return None;
        }
        let b_rounds = report::split(&b.samples.wall_s, &b.blocks)?;
        let c_rounds = report::split(&c.samples.wall_s, &c.blocks)?;
        Some(Self {
            ratio: c_median / b_median,
            saved_ms: (b_median - c_median) * 1000.0,
            rounds: b_rounds.into_iter().zip(c_rounds).collect(),
        })
    }

    /// The ratio of medians over as many rounds, drawn with replacement.
    fn replicate(&self, random: &mut Random) -> f64 {
        let (mut baseline, mut candidate) = (Vec::new(), Vec::new());
        for _ in 0..self.rounds.len() {
            let round = self.rounds[random.below(self.rounds.len())];
            baseline.extend_from_slice(round.0);
            candidate.extend_from_slice(round.1);
        }
        let median = |runs: &[f64]| Stats::of(runs).map_or(f64::NAN, |stats| stats.median);
        median(&candidate) / median(&baseline)
    }
}

/// The result of `name`, unless it failed.
pub fn valid<'a>(results: &'a Results, name: &str) -> Option<&'a ScenarioResult> {
    results
        .scenarios
        .iter()
        .find(|scenario| scenario.name == name && scenario.valid)
}

fn geometric_mean(values: impl ExactSizeIterator<Item = f64>) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let count = values.len() as f64;
    (values.map(f64::ln).sum::<f64>() / count).exp()
}

/// `SplitMix64`, seeded, so that one set of samples has one interval.
struct Random(u64);

impl Random {
    #[allow(clippy::cast_possible_truncation)]
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        // The bias of a remainder by at most 20 is far below the noise.
        ((z ^ (z >> 31)) % limit as u64) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::tests::results;

    /// Twenty rounds of every scored scenario around 50 ms, each a little
    /// different, times `factor`.
    fn suite(label: &str, factor: impl Fn(&str) -> f64) -> Results {
        let scenarios = GROUPS
            .iter()
            .flat_map(|(_, names)| *names)
            .map(|name| {
                let wall = (0..20)
                    .map(|round| 0.05 * (1.0 + f64::from(round % 7) * 0.004) * factor(name))
                    .collect();
                (*name, wall, true)
            })
            .collect();
        results(label, scenarios)
    }

    #[test]
    fn groups_weigh_the_same_whatever_they_hold() {
        // One group at a half: a quarter of the score's logarithm, though
        // the groups hold three or four scenarios.
        let baseline = suite("a", |_| 1.0);
        for (_, names) in GROUPS {
            let faster = suite("b", |name| if names.contains(&name) { 0.5 } else { 1.0 });
            let score = compare(&baseline, &faster).unwrap();
            assert!((score.share - 0.5_f64.powf(0.25)).abs() < 1e-9, "{score:?}");
        }
    }

    #[test]
    fn a_gain_within_the_noise_does_not_count() {
        let baseline = suite("a", |_| 1.0);
        let steady = compare(&baseline, &suite("b", |_| 0.9)).unwrap();
        assert!(
            steady.is_within(0.95) && !steady.is_within(0.85),
            "{steady:?}"
        );
        let mut noisy = suite("b", |_| 0.9);
        for scenario in &mut noisy.scenarios {
            for (round, wall) in scenario.samples.wall_s.iter_mut().enumerate() {
                *wall *= if round % 2 == 0 { 0.6 } else { 1.5 };
            }
        }
        let noisy = compare(&baseline, &noisy).unwrap();
        assert!(noisy.high > 1.0 && !noisy.is_within(2.0), "{noisy:?}");
    }

    /// The interval must be of the ratio that is reported. Here the median
    /// run gains 6% and the median of most rounds does too, yet a third of
    /// the runs are slower: other draws of the rounds have a slower median.
    #[test]
    fn the_interval_draws_runs_and_not_medians_of_rounds() {
        let rounds = |of: &dyn Fn(usize) -> [f64; 3]| {
            let mut results = suite("x", |_| 1.0);
            for scenario in &mut results.scenarios {
                scenario.blocks = vec![3; 20];
                scenario.samples.wall_s = (0..20).flat_map(of).collect();
            }
            results
        };
        let baseline = rounds(&|_| [0.05; 3]);
        let candidate = rounds(&|round| {
            if round < 16 {
                [0.047, 0.047, 0.06]
            } else {
                [0.06; 3]
            }
        });
        let score = compare(&baseline, &candidate).unwrap();
        assert!((score.share - 0.94).abs() < 1e-9, "{score:?}");
        assert!(score.high > 1.0, "{score:?}");
    }

    #[test]
    fn a_missing_or_failed_scenario_leaves_no_score() {
        let baseline = suite("a", |_| 1.0);
        let mut failed = suite("b", |_| 0.5);
        failed.scenarios[3].valid = false;
        assert!(compare(&baseline, &failed).is_none());
        failed.scenarios.remove(3);
        assert!(compare(&baseline, &failed).is_none());
    }

    #[test]
    fn every_scenario_exists_once() {
        let catalog: Vec<String> = crate::scenario::catalog()
            .into_iter()
            .map(|scenario| scenario.name)
            .collect();
        let mut names: Vec<&str> = GROUPS
            .iter()
            .chain(&GUARDS)
            .flat_map(|(_, names)| *names)
            .copied()
            .collect();
        for name in &names {
            assert!(catalog.iter().any(|known| known == name), "{name}");
        }
        names.sort_unstable();
        let count = names.len();
        names.dedup();
        assert_eq!(names.len(), count);
    }
}
