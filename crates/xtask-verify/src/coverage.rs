//! Coverage is monotone. New proofs may be added independently of the guard.

use vstd::prelude::*;

/// Unknown attributes could opt out of verification or change the body.
#[verus_spec(allowed =>
    ensures
        allowed ==> name@ != "trusted"@ && name@ != "external"@ &&
            name@ != "external_body"@ && name@ != "cfg_attr"@,
        allowed ==> name@ != "verus::trusted"@ && name@ != "verifier::external"@ &&
            name@ != "verifier::external_body"@,
        name@ == "verus_verify"@ || name@ == "vstd::prelude::verus_verify"@ ==> allowed == bare,
)]
pub fn attribute(name: &str, bare: bool) -> bool {
    ((name == "verus_verify" || name == "vstd::prelude::verus_verify") && bare)
        || [
            "doc",
            "allow",
            "derive",
            "expect",
            "must_use",
            "inline",
            "verus_spec",
            "vstd::prelude::verus_spec",
            "verifier::opaque",
            "verifier::spinoff_prover",
            "verifier::prophetic",
        ]
        .contains(&name)
}

/// An unconditional expression must survive even if another clause is disabled.
#[verus_spec(accepted =>
    ensures accepted == (returns_count > 0 || (!conditional_ensures && ensures_count > 0)),
)]
pub fn postcondition(
    conditional_ensures: bool,
    ensures_count: usize,
    returns_count: usize,
) -> bool {
    (!conditional_ensures && ensures_count != 0) || returns_count != 0
}

verus! {

pub fn record(checked: &mut Vec<String>, name: String, mode: &str, success: bool)
    ensures
        final(checked)@ == if success && mode@ == "exec"@ {
            old(checked)@.push(name)
        } else {
            old(checked)@
        },
{
    if success && mode == "exec" {
        checked.push(name);
    }
}

#[allow(clippy::manual_find, reason = "the proof needs the invariant over the visited prefix")]
pub fn missing<'a>(required: &'a [String], present: &[String]) -> (absent: Option<&'a String>)
    ensures
        absent.is_none() <==> forall|i: int| #![auto] 0 <= i < required.len() ==>
            present.contains(&required[i]),
        absent matches Some(name) ==> required@.contains(*name) && !present.contains(name),
{
    for name in iter: required
        invariant
            forall|i: int| #![auto] 0 <= i < iter.index() ==> present.contains(&required[i]),
    {
        if !present.contains(name) {
            return Some(name);
        }
    }
    None
}

/// A name that is in `names` more than once.
pub fn repeated(names: &[String]) -> (twice: Option<&String>)
    ensures
        twice.is_none() <==> forall|i: int, j: int| #![auto] 0 <= i < j < names.len() ==>
            names[i]@ != names[j]@,
        twice matches Some(name) ==> names@.contains(*name),
        twice matches Some(name) ==> exists|i: int, j: int| #![auto]
            0 <= i < j < names.len() && names[i]@ == name@ && names[j]@ == name@,
{
    for at in 0..names.len()
        invariant
            forall|i: int, j: int| #![auto] 0 <= i < j < at ==> names[i]@ != names[j]@,
    {
        let before = &names[..at];
        assert(forall|i: int| 0 <= i < at ==> before[i] == names[i]);
        if before.contains(&names[at]) {
            return Some(&names[at]);
        }
    }
    None
}

} // verus!
