//! What the request says of one target, looked up by the target's id, as
//! verified code (`cargo verify`): nothing here belongs to another target
//! or package. What it finds in the request's maps rests on [`maps_valid`].

#[cfg(verus_only)]
use std::collections::HashMap;

use cabin_core::{ResolvedLanguageStandards, ResolvedProfileFlags, StandardFlagConflict};
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::hash::hash_map_inv;

use super::{BuildScript, BuildScriptOutput, PlanRequest, TargetId};

verus! {

#[cfg(verus_only)]
broadcast use {vstd::laws_eq::group_laws_eq, vstd::std_specs::hash::group_hash_axioms};

pub(super) struct Unit<'a> {
    /// The build script the id names, when it names one and not a target.
    pub(super) script: Option<&'a BuildScript>,
    /// What the package's build script reported for the target.
    pub(super) reported: Option<&'a BuildScriptOutput>,
    /// The script's flags, or those of the target's package.
    pub(super) flags: Option<&'a ResolvedProfileFlags>,
    /// The package's standards. A script takes none of them.
    pub(super) standards: Option<ResolvedLanguageStandards>,
    /// Standard flags in the package's flags. A script's flags hold none.
    pub(super) conflicts: &'a [StandardFlagConflict],
}

/// What `map` holds under a package's index.
pub(super) open spec fn of_package<V>(map: &HashMap<usize, V>, package: usize) -> Option<V> {
    if map@.contains_key(package) { Some(map@[package]) } else { None }
}

/// `map` holds `value` under the target's id.
pub(super) open spec fn of_target<V>(map: &HashMap<TargetId, V>, id: TargetId, value: V) -> bool {
    exists|key: TargetId| {
        &&& #[trigger] map@.contains_key(key)
        &&& key.0 == id.0 && key.1@ == id.1@
        &&& map@[key] == value
    }
}

pub(super) open spec fn names_script(id: TargetId, script: BuildScript) -> bool {
    script.package == id.0 && super::script_label(script.build_context) == id.1@
}

/// What the proof takes from the standard library and does not prove: its
/// maps, whose keys are numbers and strings here, are well formed. The
/// request comes from code outside the proof, so no caller shows this.
pub(super) open spec fn maps_valid(request: &PlanRequest) -> bool {
    &&& hash_map_inv(request.build_script_outputs)
    &&& hash_map_inv(request.build_flags)
    &&& hash_map_inv(request.language_standards)
    &&& hash_map_inv(request.standard_flag_conflicts)
}

/// `script` is the first of `scripts` that `id` names.
pub(super) open spec fn finds_script(script: Option<&BuildScript>, scripts: Seq<BuildScript>, id: TargetId) -> bool {
    match script {
        Some(script) => exists|i: int| {
            &&& 0 <= i < scripts.len() && #[trigger] scripts[i] == *script && names_script(id, *script)
            &&& forall|j: int| 0 <= j < i ==> !names_script(id, #[trigger] scripts[j])
        },
        None => forall|i: int| 0 <= i < scripts.len() ==> !names_script(id, #[trigger] scripts[i]),
    }
}

/// The build script `id` names, when it names one and not a target.
pub(super) fn script_of<'a>(request: &PlanRequest<'a>, id: &TargetId) -> (script: Option<&'a BuildScript>)
    ensures finds_script(script, request.build_scripts@, *id),
{
    let scripts: &'a [BuildScript] = request.build_scripts;
    for script in seen: scripts
        invariant
            scripts@ == request.build_scripts@,
            forall|j: int| 0 <= j < seen.index() ==> !names_script(*id, #[trigger] scripts@[j]),
    {
        assert(scripts@[seen.index() as int] == *script);
        if script.package == id.0 && script.name() == id.1.as_str() {
            return Some(script);
        }
    }
    None
}

/// `unit` is what `request` says of the target `id`.
pub(super) open spec fn says(unit: Unit, request: &PlanRequest, id: TargetId) -> bool {
    &&& finds_script(unit.script, request.build_scripts@, id)
    &&& maps_valid(request) ==> match unit.reported {
        Some(reported) => of_target(request.build_script_outputs, id, *reported),
        None => forall|value: BuildScriptOutput| !of_target(request.build_script_outputs, id, value),
    }
    &&& match unit.script {
        Some(script) => {
            &&& unit.flags == Some(&script.flags)
            &&& unit.standards is None
            &&& unit.conflicts@.len() == 0
        },
        None => maps_valid(request) ==> {
            &&& match unit.flags {
                Some(flags) => of_package(request.build_flags, id.0) == Some(*flags),
                None => of_package(request.build_flags, id.0) is None,
            }
            &&& unit.standards == Some(match of_package(request.language_standards, id.0) {
                Some(standards) => standards,
                None => ResolvedLanguageStandards { c: None, cxx: None },
            })
            &&& unit.conflicts@ == match of_package(request.standard_flag_conflicts, id.0) {
                Some(conflicts) => conflicts@,
                None => Seq::empty(),
            }
        },
    }
}

pub(super) fn unit<'a>(request: &PlanRequest<'a>, id: &TargetId) -> (unit: Unit<'a>)
    ensures
        says(unit, request, *id),
{
    let reported = request.build_script_outputs.get(id);
    let none: &'a [StandardFlagConflict] = &[];
    assert(none@ =~= Seq::empty());
    if let Some(script) = script_of(request, id) {
        return Unit {
            script: Some(script), reported, flags: Some(&script.flags), standards: None, conflicts: none,
        };
    }
    let standards = match request.language_standards.get(&id.0) {
        Some(standards) => *standards,
        None => ResolvedLanguageStandards { c: None, cxx: None },
    };
    let conflicts: &'a [StandardFlagConflict] = match request.standard_flag_conflicts.get(&id.0) {
        Some(conflicts) => conflicts.as_slice(),
        None => none,
    };
    Unit {
        script: None, reported, flags: request.build_flags.get(&id.0), standards: Some(standards), conflicts,
    }
}

} // verus!
