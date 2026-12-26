//! Which package a command that acts on a single one means.

use vstd::prelude::*;

verus! {

/// The package that a command such as `cabin add` acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnePackage {
    /// The package of a manifest outside any workspace.
    Standalone,
    /// The package of this name, which the caller must look up.
    Named(String),
    /// A workspace root that stands for no package: ask for a name.
    Unclear,
}

impl OnePackage {
    /// `flag` is what `--package` names, `own_name` the package of the
    /// manifest, and `member` the workspace member that the command
    /// runs in.
    pub fn choose(
        in_workspace: bool, flag: Option<String>, own_name: Option<&str>, member: Option<String>,
    ) -> (choice: Self)
        ensures
            choice == if !in_workspace && (flag matches Some(name) ==>
                (own_name matches Some(own) && own@ == name@)) {
                OnePackage::Standalone
            } else {
                match (flag, member) {
                    (Some(name), _) => OnePackage::Named(name),
                    (None, Some(name)) => OnePackage::Named(name),
                    (None, None) => OnePackage::Unclear,
                }
            },
    {
        let names_itself = match (&flag, own_name) {
            (Some(name), Some(own)) => name.as_str() == own,
            (Some(_), None) => false,
            (None, _) => true,
        };
        if !in_workspace && names_itself {
            OnePackage::Standalone
        } else if let Some(name) = flag {
            OnePackage::Named(name)
        } else if let Some(name) = member {
            OnePackage::Named(name)
        } else {
            OnePackage::Unclear
        }
    }
}

} // verus!
