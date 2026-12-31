//! The active-day clock and the plans recorded on its current day, as
//! verified code (`cargo verify`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use vstd::prelude::*;

use super::FORMAT_VERSION;
#[cfg(verus_only)]
use super::select::{PROTECTED_AGE, age};
use super::stamp::stamp;
#[cfg(verus_only)]
use super::stamp::{listed, sound, stamped};

/// The active-day clock.
#[derive(Debug, Serialize, Deserialize)]
#[verus_verify]
#[serde(remote = "State", deny_unknown_fields)]
pub struct State {
    pub version: u32,
    /// UTC day (days since the Unix epoch) of the latest recorded use.
    pub day: u64,
    /// Active days counted so far; products record the index they were
    /// last used at.
    pub index: u64,
    /// Index at which the latest complete collection ran.
    pub collected: u64,
    /// [`super::plan_digest`]s of the plans recorded on active day
    /// `index`, oldest first.  No product of one holds an earlier
    /// stamp (a later one after a lost clock, none after a lost
    /// catalog), so a command that finds its plan here records nothing.
    pub plans: Vec<String>,
}

cabin_core::impl_serde!(Serialize, Deserialize for State);

verus! {

impl State {
    pub(super) fn new(today: u64) -> (state: Self)
        ensures
            state.version == FORMAT_VERSION,
            state.day == today,
            state.index == 1,
            state.collected == 1,
            state.plans@.len() == 0,
    {
        Self {
            version: FORMAT_VERSION,
            day: today,
            index: 1,
            collected: 1,
            plans: Vec::new(),
        }
    }

    pub fn due(&self) -> (due: bool)
        ensures due == (self.collected < self.index),
    {
        self.collected < self.index
    }
}

/// Plans [`State`] remembers per active day; recording another forgets
/// the oldest.
pub const RECORDED_PLANS: usize = 16;

/// The count of active days once the day `today` is counted after the
/// day `day`: one more for a later day, and never less.
pub open spec fn index_on(day: u64, index: u64, today: u64) -> u64 {
    if today > day && index < u64::MAX {
        (index + 1) as u64
    } else {
        index
    }
}

/// The plans recorded on the active day of `today`: none yet when it
/// is a later day than `day`.
pub open spec fn plans_on(day: u64, plans: Seq<String>, today: u64) -> Seq<String> {
    if today > day {
        Seq::empty()
    } else {
        plans
    }
}

/// Whether `plan` is one of `plans`.
pub open spec fn recalls(plans: Seq<String>, plan: Seq<char>) -> bool {
    exists|p: int| 0 <= p < plans.len() && #[trigger] plans[p]@ == plan
}

/// `plans` once `plan` is recorded: as they are when it is one of
/// them, and otherwise with it last, without the oldest when
/// [`RECORDED_PLANS`] are remembered.
pub open spec fn remembering(plans: Seq<String>, plan: String) -> Seq<String> {
    if recalls(plans, plan@) {
        plans
    } else if plans.len() == RECORDED_PLANS {
        plans.remove(0).push(plan)
    } else {
        plans.push(plan)
    }
}

/// Whether `catalog` holds no stamp earlier than `index` for `path`.
/// This is about the catalog key as spelled. An absent key cannot
/// authorize removal. Grouping spellings of the same file is a
/// separate obligation of [`super::collect`].
pub open spec fn fresh(catalog: Map<Seq<char>, u64>, path: Seq<char>, index: u64) -> bool {
    catalog.contains_key(path) ==> catalog[path] >= index
}

/// Whether every product of every one of `plans` is [`fresh`] at
/// `index`, where `of` gives the products of the plan a digest names.
pub open spec fn remembered(
    plans: Seq<String>,
    of: spec_fn(Seq<char>) -> Seq<String>,
    catalog: Map<Seq<char>, u64>,
    index: u64,
) -> bool {
    forall|p: int, i: int|
        0 <= p < plans.len() && 0 <= i < of(plans[p]@).len() ==> fresh(
            catalog,
            #[trigger] of(plans[p]@)[i]@,
            index,
        )
}

impl State {
    /// Count `today` as an active day.  A clock that went backwards
    /// only moves `day`, so neither a jump forward nor its correction
    /// adds more than one active day.  At the last count, ages freeze.
    /// Once collected at that count, no further automatic collection
    /// is due until the clock is reset.
    pub fn advance(&mut self, today: u64) -> (changed: bool)
        ensures
            changed == (today != old(self).day),
            final(self).version == old(self).version,
            final(self).day == today,
            final(self).index == index_on(old(self).day, old(self).index, today),
            final(self).collected == old(self).collected,
            final(self).plans@ == plans_on(old(self).day, old(self).plans@, today),
    {
        if today == self.day {
            return false;
        }
        if today > self.day {
            self.index = self.index.saturating_add(1);
            self.plans.clear();
        }
        self.day = today;
        true
    }

    /// Whether `plan` is remembered as recorded on the active day
    /// `today` was counted as.
    pub fn recorded(&self, today: u64, plan: &String) -> (recorded: bool)
        ensures
            recorded == (self.day == today && recalls(self.plans@, plan@)),
    {
        self.day == today && self.recalls(plan)
    }

    fn recalls(&self, plan: &String) -> (found: bool)
        ensures
            found == recalls(self.plans@, plan@),
    {
        let found = self.plans.contains(plan);
        proof {
            if found {
                let p = choose|p: int|
                    #![auto]
                    0 <= p < self.plans@.len() && self.plans@[p]@ == plan@;
                assert(self.plans@[p]@ == plan@);
            }
        }
        found
    }

    /// Remember `plan` as recorded on the current active day.  Returns
    /// whether it was not remembered yet.
    pub fn remember(&mut self, plan: String) -> (changed: bool)
        ensures
            changed == !recalls(old(self).plans@, plan@),
            final(self).version == old(self).version,
            final(self).day == old(self).day,
            final(self).index == old(self).index,
            final(self).collected == old(self).collected,
            final(self).plans@ == remembering(old(self).plans@, plan),
    {
        if self.recalls(&plan) {
            return false;
        }
        if self.plans.len() == RECORDED_PLANS {
            self.plans.remove(0);
        }
        self.plans.push(plan);
        true
    }

    /// Record a use of `products` on the day `today`: count the day,
    /// stamp each product in `entries` with the count, unless it holds
    /// a later stamp, and remember `plan`, the digest of the plan whose
    /// products under the build directory they are.  Returns whether
    /// `entries` changed and whether `self` did.
    ///
    /// Given `sound`, a later command that finds the plan remembered
    /// may write nothing.  `lemma_recording_remembers` proves that a
    /// recording keeps each product of every remembered plan either
    /// absent from the catalog or stamped with
    /// the current count or a later one, when the clock and the catalog
    /// it started from had them so; `lemma_remembered_use_is_protected`
    /// proves that a collection then finds such a product within the
    /// protected age.
    pub fn record(
        &mut self,
        entries: &mut BTreeMap<String, u64>,
        products: &[String],
        plan: String,
        today: u64,
    ) -> (changed: (bool, bool))
        ensures
            final(self).version == old(self).version,
            final(self).day == today,
            final(self).index == index_on(old(self).day, old(self).index, today),
            final(self).collected == old(self).collected,
            final(self).plans@ == remembering(
                plans_on(old(self).day, old(self).plans@, today),
                plan,
            ),
            changed.1 == (today != old(self).day || !recalls(
                plans_on(old(self).day, old(self).plans@, today),
                plan@,
            )),
            sound(old(entries)) ==> {
                let before = old(entries).deep_view();
                let after = final(entries).deep_view();
                &&& sound(final(entries))
                &&& stamped(before, after, products@, products@.len() as int, final(self).index)
                &&& changed.0 <==> after != before
            },
    {
        let counted = self.advance(today);
        let stamped = stamp(entries, products, self.index);
        let remembered = self.remember(plan);
        (stamped, counted || remembered)
    }
}

/// A use recorded on the active day `at` keeps `path` fresh at any
/// `index` no later: it lowers no stamp and writes none earlier than
/// `at`.
pub proof fn lemma_use_keeps_fresh(
    before: Map<Seq<char>, u64>,
    after: Map<Seq<char>, u64>,
    products: Seq<String>,
    at: u64,
    path: Seq<char>,
    index: u64,
)
    requires
        stamped(before, after, products, products.len() as int, at),
        fresh(before, path, index),
        index <= at,
    ensures
        fresh(after, path, index),
{
}

/// [`State::record`] keeps plans remembered.  The clock holds `plans`
/// at the count `index`, counted on `day`; `before` is the catalog the
/// stamping starts from and `after` the one it leaves.  Then `plans`
/// are remembered in `after` at `index`, which is what another command
/// reads once the catalog is written and the clock is not yet, and the
/// plans the clock then holds are remembered in `after` at its new
/// count.
///
/// When the catalog on disk is missing, malformed or invalid, the
/// recording starts from an empty catalog and a clock without plans.
/// Two uses of the lemma cover it, both with `before` empty: with the
/// plans on disk for `plans`, the first conclusion is what stands
/// between the two writes, and with no plans, the second is what
/// stands after both.
///
/// Assumes that within this catalog a digest always identifies the
/// same ordered relative products. This needs unambiguous path framing,
/// no hash collision and a consistent build directory.
pub proof fn lemma_recording_remembers(
    of: spec_fn(Seq<char>) -> Seq<String>,
    day: u64,
    index: u64,
    plans: Seq<String>,
    before: Map<Seq<char>, u64>,
    after: Map<Seq<char>, u64>,
    products: Seq<String>,
    plan: String,
    today: u64,
)
    requires
        remembered(plans, of, before, index),
        of(plan@) == products,
        stamped(before, after, products, products.len() as int, index_on(day, index, today)),
    ensures
        remembered(plans, of, after, index),
        remembered(
            remembering(plans_on(day, plans, today), plan),
            of,
            after,
            index_on(day, index, today),
        ),
{
    let at = index_on(day, index, today);
    let counted = plans_on(day, plans, today);
    let kept = remembering(counted, plan);
    assert forall|p: int, i: int| 0 <= p < plans.len() && 0 <= i < of(plans[p]@).len() implies fresh(
        after,
        #[trigger] of(plans[p]@)[i]@,
        index,
    ) by {
        lemma_use_keeps_fresh(before, after, products, at, of(plans[p]@)[i]@, index);
    }
    assert forall|p: int, i: int| 0 <= p < kept.len() && 0 <= i < of(kept[p]@).len() implies fresh(
        after,
        #[trigger] of(kept[p]@)[i]@,
        at,
    ) by {
        if kept[p]@ == plan@ {
            assert(listed(products, products.len() as int, products[i]@));
        } else {
            // One of `counted`, which are `plans` when the count is
            // `index` and none otherwise.
            let q = choose|q: int| 0 <= q < plans.len() && plans[q] == kept[p] && at == index;
            assert(fresh(after, of(plans[q]@)[i]@, index));
        }
    }
}

/// A command that finds `plan` remembered and writes nothing leaves
/// each product of the plan where a collection on the active day `now`,
/// the day `index` of the clock it read or the one after it, finds it
/// within `PROTECTED_AGE`, when the catalog holds it at all.
pub proof fn lemma_remembered_use_is_protected(
    plans: Seq<String>,
    of: spec_fn(Seq<char>) -> Seq<String>,
    catalog: Map<Seq<char>, u64>,
    index: u64,
    plan: Seq<char>,
    product: int,
    now: u64,
)
    requires
        remembered(plans, of, catalog, index),
        recalls(plans, plan),
        0 <= product < of(plan).len(),
        catalog.contains_key(of(plan)[product]@),
        now <= index + PROTECTED_AGE,
    ensures
        age(now, catalog[of(plan)[product]@]) <= PROTECTED_AGE,
{
    let p = choose|p: int| 0 <= p < plans.len() && #[trigger] plans[p]@ == plan;
    assert(fresh(catalog, of(plans[p]@)[product]@, index));
}

} // verus!
