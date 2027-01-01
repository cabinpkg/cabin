//! What the checks of one version add up to.
//!
//! Verus proves which answers lead to which verdict, whatever the checks
//! behind them do.

use vstd::prelude::*;

use crate::{Reason, Verdict};

verus! {

/// The first of `items` that is not the same on both sides.  `same` compares
/// an item only if all before it are, so it may rely on that.
pub(crate) fn first_difference<T: Copy, Same: Fn(T) -> bool>(items: &[T], same: Same) -> (first: Option<T>)
    requires
        forall|i: int| 0 <= i < items@.len()
            && (forall|k: int| 0 <= k < i ==> same.ensures((#[trigger] items@[k],), true))
            ==> same.requires((#[trigger] items@[i],)),
    ensures
        match first {
            None => forall|i: int| 0 <= i < items@.len() ==> same.ensures((#[trigger] items@[i],), true),
            Some(item) => exists|i: int| {
                &&& 0 <= i < items@.len() && #[trigger] items@[i] == item && same.ensures((item,), false)
                &&& forall|k: int| 0 <= k < i ==> same.ensures((#[trigger] items@[k],), true)
            },
        },
{
    for item in seen: items
        invariant
            forall|i: int| 0 <= i < items@.len()
                && (forall|k: int| 0 <= k < i ==> same.ensures((#[trigger] items@[k],), true))
                ==> same.requires((#[trigger] items@[i],)),
            forall|k: int| 0 <= k < seen.index@ ==> same.ensures((#[trigger] items@[k],), true),
    {
        if !same(*item) {
            assert(items@[seen.index@] == *item);
            return Some(*item);
        }
    }
    None
}

/// The verdict on an archive that the scan read as `scanned`.
///
/// `consistent` compares it with its row in the registry, and tells what the
/// manifest declares as upstream.  `rebuilds` then builds the package from
/// that and the `supplied` upstream archive.  Each runs only if everything
/// before it passed.  An error is no verdict; `missing` and `unexpected` are
/// those for an upstream archive that is not there although one is declared,
/// and the reverse.
///
/// The contract names an answer that the check can give, not the one it gave.
/// That is enough: it holds for every check, so also for one that has a single
/// answer to give, and nothing here can tell which kind a check is.
pub(crate) fn judge<Scan, Upstream, Archive, Error, Consistent, Rebuilds>(
    scanned: Result<Scan, Reason>,
    consistent: Consistent,
    supplied: Option<Archive>,
    missing: Error,
    unexpected: Error,
    rebuilds: Rebuilds,
) -> (verdict: Result<Verdict, Error>)
    where
        Consistent: FnOnce(&Scan) -> Result<Result<Option<Upstream>, Reason>, Error>,
        Rebuilds: FnOnce(&Scan, Upstream, Archive) -> Result<Option<Reason>, Error>,
    requires
        forall|scan: &Scan| consistent.requires((scan,)),
        forall|scan: &Scan, declared: Upstream, archive: Archive| rebuilds.requires((scan, declared, archive)),
    ensures
        match scanned {
            Err(reason) => rejected(verdict, reason),
            Ok(scan) => exists|answer| #[trigger] consistent.ensures((&scan,), answer) && match (answer, supplied) {
                (Err(error), _) => verdict == Err::<Verdict, _>(error),
                (Ok(Err(reason)), _) => rejected(verdict, reason),
                (Ok(Ok(None)), None) => verdict == Ok::<_, Error>(Verdict::Verified),
                (Ok(Ok(Some(_))), None) => verdict == Err::<Verdict, _>(missing),
                (Ok(Ok(None)), Some(_)) => verdict == Err::<Verdict, _>(unexpected),
                (Ok(Ok(Some(declared))), Some(archive)) => exists|answer| {
                    &&& #[trigger] rebuilds.ensures((&scan, declared, archive), answer)
                    &&& match answer {
                        Err(error) => verdict == Err::<Verdict, _>(error),
                        Ok(Some(reason)) => rejected(verdict, reason),
                        Ok(None) => verdict == Ok::<_, Error>(Verdict::Verified),
                    }
                },
            },
        },
{
    let scan = match scanned {
        Ok(scan) => scan,
        Err(reason) => return Ok(rejection(reason)),
    };
    let declared = match consistent(&scan)? {
        Ok(declared) => declared,
        Err(reason) => return Ok(rejection(reason)),
    };
    match (declared, supplied) {
        (None, None) => Ok(Verdict::Verified),
        (Some(_), None) => Err(missing),
        (None, Some(_)) => Err(unexpected),
        (Some(declared), Some(archive)) => match rebuilds(&scan, declared, archive)? {
            Some(reason) => Ok(rejection(reason)),
            None => Ok(Verdict::Verified),
        },
    }
}

/// `verdict` rejects the archive for `reason` alone.
pub(crate) open spec fn rejected<Error>(verdict: Result<Verdict, Error>, reason: Reason) -> bool {
    verdict matches Ok(Verdict::Rejected(reasons)) && reasons@ == seq![reason]
}

fn rejection(reason: Reason) -> (verdict: Verdict)
    ensures rejected(Ok::<_, ()>(verdict), reason),
{
    let reasons = vec![reason];
    assert(reasons@ =~= seq![reason]);
    Verdict::Rejected(reasons)
}

} // verus!
