//! That a planned target compiles each of its sources and archives or
//! links the object: the check the planner makes of its own actions
//! before it goes on to the next target, with a Verus proof of what an
//! accepted target has.

#[cfg(verus_only)]
use cabin_driver::lower::edge_inputs;
#[cfg(verus_only)]
use cabin_driver::path_text;
#[cfg(verus_only)]
use cabin_driver::products::edge_outputs;
use cabin_driver::{BuildAction, CompileMode, path_str};
use camino::Utf8PathBuf;
use vstd::prelude::*;

verus! {

/// Where the planner says a source's object is made and taken in.
#[derive(Clone, Copy)]
pub enum Place {
    /// Nowhere yet.
    Missing,
    /// Nowhere: the toolchain has no assembler for the source.  The
    /// planner records that, and [`crate::validate_planned_standards`]
    /// refuses to build the graph.
    Unassembled,
    /// Made by `actions[action]`, the `input`th input of the target's
    /// archive or link.
    At { action: usize, input: usize },
}

/// Whether `action` makes the object of a source: a compile in object
/// mode, or an assemble.
pub open spec fn makes_object(action: BuildAction) -> bool {
    match action {
        BuildAction::Compile(compile) => compile.mode is Object,
        BuildAction::Assemble(_) => true,
        _ => false,
    }
}

/// Whether `action` is what ends a target: its archive or its link.
pub open spec fn ends_target(action: BuildAction) -> bool {
    action is Archive || action is Link
}

/// Whether the edge of `actions[action]` makes an object of `source`
/// that the edge of the last action, the target's archive or link,
/// has for its `input`th input.
pub open spec fn placed_at(
    source: Utf8PathBuf,
    actions: Seq<BuildAction>,
    action: int,
    input: int,
) -> bool {
    &&& 0 <= action < actions.len()
    &&& makes_object(actions[action])
    &&& path_text(edge_inputs(actions[action])[0]) == path_text(source)
    &&& ends_target(actions.last())
    &&& 0 <= input < edge_inputs(actions.last()).len()
    &&& path_text(edge_inputs(actions.last())[input]) == path_text(
        edge_outputs(actions[action])[0],
    )
}

/// Whether `place` is where the object of `source` is made and taken
/// in.
pub open spec fn placed(source: Utf8PathBuf, place: Place, actions: Seq<BuildAction>) -> bool {
    place matches Place::At { action, input } && placed_at(
        source,
        actions,
        action as int,
        input as int,
    )
}

/// Whether one of `actions` makes an object of `source` that the last
/// of them, the target's archive or link, takes in.
pub open spec fn planned(source: Utf8PathBuf, actions: Seq<BuildAction>) -> bool {
    exists|action: int, input: int| #[trigger] placed_at(source, actions, action, input)
}

/// The inputs of an archive or a link.
fn inputs(action: &BuildAction) -> (taken_in: Option<&[Utf8PathBuf]>)
    ensures
        match taken_in {
            Some(taken_in) => ends_target(*action) && taken_in@ == edge_inputs(*action),
            None => !ends_target(*action),
        },
{
    match action {
        BuildAction::Archive(archive) => Some(archive.inputs.as_slice()),
        BuildAction::Link(link) => Some(link.inputs.as_slice()),
        _ => None,
    }
}

/// Whether `places` has the `i`th of `sources` rightly, or as one the
/// toolchain cannot assemble.
pub open spec fn accounted(
    sources: Seq<Utf8PathBuf>,
    places: Seq<Place>,
    actions: Seq<BuildAction>,
    i: int,
) -> bool {
    i < places.len() && (places[i] is Unassembled || placed(sources[i], places[i], actions))
}

/// The first of `sources` that `places` does not place among `actions`,
/// the last of which is the target's archive or link.  With none, that
/// action takes in an object of each source but those the toolchain
/// cannot assemble.
pub fn first_unplaced(sources: &[Utf8PathBuf], places: &[Place], actions: &[BuildAction]) -> (first:
    Option<usize>)
    ensures
        match first {
            None => forall|i: int|
                0 <= i < sources@.len() ==> i < places@.len() && (#[trigger] places@[i]
                    is Unassembled || planned(sources@[i], actions@)),
            Some(first) => {
                &&& first < sources@.len()
                &&& !accounted(sources@, places@, actions@, first as int)
                &&& forall|i: int| 0 <= i < first ==> #[trigger] accounted(sources@, places@, actions@, i)
            },
        },
{
    let mut i = 0;
    while i < sources.len()
        invariant
            i <= sources.len(),
            forall|j: int| 0 <= j < i ==> #[trigger] accounted(sources@, places@, actions@, j),
        decreases sources.len() - i,
    {
        if i >= places.len() {
            return Some(i);
        }
        let right = match places[i] {
            Place::Missing => false,
            Place::Unassembled => true,
            Place::At { action, input } => action < actions.len() && match inputs(
                &actions[actions.len() - 1],
            ) {
                Some(taken_in) => input < taken_in.len() && match &actions[action] {
                    BuildAction::Compile(compile) => matches!(compile.mode, CompileMode::Object)
                        && path_str(&compile.source) == path_str(&sources[i]) && path_str(
                        &taken_in[input],
                    ) == path_str(&compile.object),
                    BuildAction::Assemble(assemble) => path_str(&assemble.source) == path_str(
                        &sources[i],
                    ) && path_str(&taken_in[input]) == path_str(&assemble.object),
                    _ => false,
                },
                None => false,
            },
        };
        if !right {
            return Some(i);
        }
        proof {
            assert(actions@.len() > 0 ==> actions@.last() == actions@[actions@.len() - 1]);
        }
        i += 1;
    }
    proof {
        assert forall|i: int| 0 <= i < sources@.len() implies i < places@.len() && (
        #[trigger] places@[i] is Unassembled || planned(sources@[i], actions@)) by {
            assert(accounted(sources@, places@, actions@, i));
            if let Place::At { action, input } = places@[i] {
                assert(placed_at(sources@[i], actions@, action as int, input as int));
            }
        }
    }
    None
}

} // verus!

#[cfg(test)]
mod tests {
    use cabin_driver::{ArchiveAction, AssembleAction};

    use super::*;

    fn assemble(source: &str, object: &str) -> BuildAction {
        BuildAction::Assemble(AssembleAction {
            assembler: "as".into(),
            target: None,
            sysroot: None,
            source: source.into(),
            object: object.into(),
            depfile: None,
            include_dirs: Vec::new(),
            defines: Vec::new(),
            pic: false,
            description: String::new(),
        })
    }

    fn archive(inputs: &[&str]) -> BuildAction {
        BuildAction::Archive(ArchiveAction {
            archiver: "ar".into(),
            windows_rsp_quoting: false,
            output: "lib.a".into(),
            inputs: inputs.iter().map(Utf8PathBuf::from).collect(),
            description: String::new(),
        })
    }

    #[test]
    fn a_source_is_placed_only_where_its_object_is_made_and_taken_in() {
        let sources = ["a.s".into(), "b.s".into()];
        let actions = [
            assemble("a.s", "a.o"),
            assemble("b.s", "b.o"),
            archive(&["a.o", "b.o"]),
        ];
        let at = |action, input| Place::At { action, input };
        let unplaced = |places: [Place; 2]| first_unplaced(&sources, &places, &actions);

        assert_eq!(unplaced([at(0, 0), at(1, 1)]), None);
        assert_eq!(unplaced([at(0, 0), Place::Unassembled]), None);
        assert_eq!(unplaced([at(0, 0), Place::Missing]), Some(1));
        // Another source's action, and another object's input.
        assert_eq!(unplaced([at(1, 1), at(1, 1)]), Some(0));
        assert_eq!(unplaced([at(0, 0), at(1, 0)]), Some(1));
        assert_eq!(first_unplaced(&sources, &[at(0, 0)], &actions), Some(1));
        // The last action is no archive and no link.
        assert_eq!(
            first_unplaced(&sources, &[at(0, 0)], &actions[..2]),
            Some(0)
        );
        // An object under another spelling is another file to Ninja.
        let respelled = [assemble("a.s", "obj/a.o"), archive(&["obj/./a.o"])];
        assert_eq!(
            first_unplaced(&sources[..1], &[at(0, 0)], &respelled),
            Some(0)
        );
    }
}
