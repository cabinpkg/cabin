//! Rebuild the package a recipe describes.
//!
//! A recipe is what a registry stores for a package that declares
//! `[package.upstream]`: the manifest, the patches it declares and its
//! root build script.  The package's source tree is the pinned upstream
//! archive transformed as the manifest declares
//! ([`materialize_upstream`]), with the recipe's files on top, cut down
//! to the files packaging that tree would archive
//! ([`cabin_package::package_files`]).
//!
//! Everything that needs a recipe's tree rebuilds it here, so the tree
//! a publisher tested is the tree a user builds.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cabin_core::{Package, UpstreamProvenance};
use cabin_package::archive::{BUILD_SCRIPT_NAMES, MAX_ENTRIES};
use camino::Utf8Path;
use thiserror::Error;

use crate::materialize::{MaterializeDefect, MaterializeError, PatchFetch, materialize_upstream};
use crate::patch::{create_would_conflict, path_is_case_exact};

const MANIFEST: &str = "cabin.toml";

/// Why a recipe did not become a source tree.
#[derive(Debug, Error)]
pub enum RecipeError {
    #[error("failed to parse the recipe's manifest at {}: {source}", path.display())]
    Manifest {
        path: PathBuf,
        #[source]
        source: Box<cabin_manifest::ManifestError>,
    },

    #[error(
        "the manifest at {} declares no `[package.upstream]` to rebuild the package from",
        path.display()
    )]
    NoUpstream { path: PathBuf },

    #[error(
        "the recipe holds `{0}`, which is not its manifest, a patch the manifest declares or a root build script"
    )]
    ForeignFile(String),

    #[error(transparent)]
    Materialize(#[from] MaterializeError),

    #[error(
        "the upstream tree holds a root `{0}`; a package's build script has to be a file of its recipe"
    )]
    UpstreamBuildScript(&'static str),

    #[error(transparent)]
    Package(#[from] cabin_package::PackageError),

    #[error("the rebuilt source tree has more than {MAX_ENTRIES} directories")]
    TooManyDirectories,

    #[error("failed to access {}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// A recipe extracted into a directory.
#[derive(Debug)]
pub struct Recipe {
    dir: PathBuf,
    package: Package,
    upstream: UpstreamProvenance,
}

impl Recipe {
    /// Read the recipe in `dir`.
    ///
    /// # Errors
    /// [`RecipeError::Manifest`] for a manifest that does not load, and
    /// [`RecipeError::NoUpstream`] for one without a package that
    /// declares `[package.upstream]`.
    pub fn load(dir: &Path) -> Result<Self, RecipeError> {
        let path = dir.join(MANIFEST);
        // `Cabin.toml` is not the manifest, where the filesystem
        // ignores case either.
        let parsed =
            if path_is_case_exact(dir, MANIFEST).map_err(|source| io_error(dir, source))? {
                cabin_manifest::load_manifest(&path)
            } else {
                Err(cabin_manifest::ManifestError::Io {
                    path: path.clone(),
                    source: io::ErrorKind::NotFound.into(),
                })
            }
            .map_err(|source| RecipeError::Manifest {
                path: path.clone(),
                source: Box::new(source),
            })?;
        let Some(package) = parsed.package else {
            return Err(RecipeError::NoUpstream { path });
        };
        let Some(upstream) = package.upstream.clone() else {
            return Err(RecipeError::NoUpstream { path });
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            package,
            upstream,
        })
    }

    /// The upstream archive the recipe pins.
    #[must_use]
    pub fn upstream(&self) -> &UpstreamProvenance {
        &self.upstream
    }

    /// The first of `files` that is not the recipe's: its manifest, a
    /// patch the manifest declares, or a root build script.
    #[must_use]
    pub fn foreign<'a>(&self, files: &'a [String]) -> Option<&'a str> {
        files
            .iter()
            .map(String::as_str)
            .find(|file| !is_own(&self.upstream, file))
    }

    /// Rebuild the package's source tree from `upstream_archive` into
    /// `dest`, which is created and must not already hold files.  The
    /// whole upstream tree is assembled in a sibling of `dest` first;
    /// `dest` receives only the files the package's archive would.
    ///
    /// # Errors
    /// See [`RecipeError`].  A failure may leave `dest` partly written.
    pub fn rebuild(&self, upstream_archive: &Path, dest: &Path) -> Result<(), RecipeError> {
        let mut tree: OsString = dest.as_os_str().to_owned();
        tree.push(".upstream");
        let tree = PathBuf::from(tree);
        let result = fresh_dir(&tree).and_then(|()| self.assemble(upstream_archive, &tree, dest));
        let _ = fs::remove_dir_all(&tree);
        result
    }

    fn assemble(
        &self,
        upstream_archive: &Path,
        tree: &Path,
        dest: &Path,
    ) -> Result<(), RecipeError> {
        let mut fetch_patch = |path: &Utf8Path| {
            let file = self.dir.join(path.as_std_path());
            let failed = |source| MaterializeError::Io {
                path: file.clone(),
                source,
            };
            if !self.holds(path.as_str()).map_err(failed)? {
                return Ok(PatchFetch::Missing);
            }
            fs::read(&file).map(PatchFetch::Found).map_err(failed)
        };
        materialize_upstream(&self.upstream, upstream_archive, tree, &mut fetch_patch)?;

        // A build script runs on the machine of everyone who builds
        // the package, so it has to be a file the registry stores: the
        // upstream archive and the patches may not supply one.  Checked
        // under the collision fold, since a case-insensitive filesystem
        // would let the recipe's script replace an upstream `Build.c`.
        for script in BUILD_SCRIPT_NAMES {
            if create_would_conflict(tree, script).map_err(|source| io_error(tree, source))? {
                return Err(RecipeError::UpstreamBuildScript(script));
            }
        }

        // The manifest replaces a root `cabin.toml` upstream ships.  A
        // directory of that name, or another spelling of it, would make
        // the tree depend on whether the filesystem ignores case.
        let replaces = path_is_case_exact(tree, MANIFEST)
            .map_err(|source| io_error(tree, source))?
            && tree.join(MANIFEST).is_file();
        if !replaces
            && create_would_conflict(tree, MANIFEST).map_err(|source| io_error(tree, source))?
        {
            return Err(
                MaterializeError::Defect(MaterializeDefect::ArchiveInvalid(Some("file set")))
                    .into(),
            );
        }

        // The recipe's files go on top: its patches, which
        // `materialize_upstream` proved shadow nothing, its build
        // script, and last the manifest, over a root `cabin.toml`
        // upstream may ship.
        let mut placed: Vec<&str> = self
            .upstream
            .patches()
            .iter()
            .map(|patch| patch.as_str())
            .collect();
        for script in BUILD_SCRIPT_NAMES {
            if self
                .holds(script)
                .map_err(|source| io_error(&self.dir, source))?
            {
                placed.push(script);
            }
        }
        placed.push(MANIFEST);
        for path in placed {
            let to = tree.join(path);
            create_parent(&to)?;
            fs::copy(self.dir.join(path), &to).map_err(|source| io_error(&to, source))?;
        }

        // Extraction capped the upstream directories; the copy steps,
        // empty files and patches can add to them.  This may come after
        // them: the caps on declared files and on patch entries (1,024
        // of at most 256 bytes each) bound what those steps create, and
        // [`Self::rebuild`] removes a refused tree.
        if directories(tree).map_err(|source| io_error(tree, source))? > MAX_ENTRIES {
            return Err(RecipeError::TooManyDirectories);
        }

        let files = cabin_package::package_files(&self.package, tree, None)?;
        fs::create_dir_all(dest).map_err(|source| io_error(dest, source))?;
        for file in files {
            let to = dest.join(&file.rel_path);
            create_parent(&to)?;
            fs::rename(&file.abs_path, &to).map_err(|source| io_error(&to, source))?;
        }
        Ok(())
    }

    /// Whether the recipe holds a file spelled exactly `rel`.  Asking
    /// the filesystem alone would find `Build.c` for `build.c` where
    /// it ignores case, and the package would have a build script on
    /// those hosts only.
    fn holds(&self, rel: &str) -> io::Result<bool> {
        Ok(path_is_case_exact(&self.dir, rel)? && self.dir.join(rel).is_file())
    }
}

fn is_own(upstream: &UpstreamProvenance, file: &str) -> bool {
    file == MANIFEST
        || BUILD_SCRIPT_NAMES.contains(&file)
        || upstream.patches().iter().any(|patch| patch == file)
}

fn io_error(path: &Path, source: io::Error) -> RecipeError {
    RecipeError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// The number of directories below `root`, which holds no symlinks.
fn directories(root: &Path) -> io::Result<usize> {
    let mut pending = vec![root.to_path_buf()];
    let mut found = 0;
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                found += 1;
                pending.push(entry.path());
            }
        }
    }
    Ok(found)
}

fn create_parent(path: &Path) -> Result<(), RecipeError> {
    match path.parent() {
        Some(parent) => fs::create_dir_all(parent).map_err(|source| io_error(parent, source)),
        None => Ok(()),
    }
}

fn fresh_dir(dir: &Path) -> Result<(), RecipeError> {
    match fs::remove_dir_all(dir) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(io_error(dir, err)),
        _ => {}
    }
    fs::create_dir_all(dir).map_err(|source| io_error(dir, source))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use assert_fs::TempDir;
    use assert_fs::prelude::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::assert_matches;

    /// A `tar.gz` of `files` under the root directory `lib-1.0/`,
    /// returning its SHA-256.
    pub(crate) fn upstream_archive(path: &Path, files: &[(&str, &str)]) -> String {
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        for (name, body) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("lib-1.0/{name}"), body.as_bytes())
                .unwrap();
        }
        let bytes = builder.into_inner().unwrap().finish().unwrap();
        fs::write(path, &bytes).unwrap();
        cabin_core::hash::hash_reader(bytes.as_slice()).unwrap()
    }

    /// A manifest pinning the archive with `checksum`; `patches` is
    /// its `[package.upstream] patches` line, or nothing.
    pub(crate) fn manifest(checksum: &str, patches: &str) -> String {
        let (include, rest) = match patches {
            "" => ("", String::new()),
            patches => (r#", "patches""#, format!("patches = {patches}\n")),
        };
        format!(
            r#"[package]
name = "cabin-ports/lib"
version = "1.0.0"
c-standard = "c11"
include = ["include", "src"{include}]

[package.upstream]
url = "https://example.com/lib-1.0.tar.gz"
checksum = "sha256:{checksum}"
format = "tar.gz"
strip-prefix = "lib-1.0"
{rest}
[target.lib]
type = "library"
sources = ["src/lib.c"]
include-dirs = ["include"]
"#
        )
    }

    const PATCH: &str = "--- a/src/lib.c
+++ b/src/lib.c
@@ -1 +1 @@
-int lib(void) { return 1; }
+int lib(void) { return 2; }
";

    pub(crate) const UPSTREAM: [(&str, &str); 3] = [
        ("src/lib.c", "int lib(void) { return 1; }\n"),
        ("include/lib.h", "int lib(void);\n"),
        ("docs/guide.txt", "not part of the package\n"),
    ];

    fn files_under(dir: &Path) -> Vec<String> {
        let files = cabin_package::archive::collect_package_files(dir, None, &[]).unwrap();
        files.into_iter().map(|file| file.rel_path).collect()
    }

    /// The tree holds the manifest, the patched upstream files the
    /// manifest's `include` selects, the patch and the recipe's build
    /// script - and nothing else of the upstream archive, nor of the
    /// recipe: `Build.cpp` is not `build.cpp`, on a filesystem that
    /// ignores case either.
    #[test]
    fn a_recipe_rebuilds_into_the_files_its_archive_would_hold() {
        let dir = TempDir::new().unwrap();
        let archive = dir.path().join("lib.tar.gz");
        let checksum = upstream_archive(&archive, &UPSTREAM);
        let recipe = dir.child("recipe");
        let manifest = manifest(&checksum, r#"["patches/two.patch"]"#);
        recipe.child("cabin.toml").write_str(&manifest).unwrap();
        recipe.child("patches/two.patch").write_str(PATCH).unwrap();
        recipe
            .child("build.c")
            .write_str("int main(void) { return 0; }\n")
            .unwrap();
        recipe
            .child("Build.cpp")
            .write_str("int main() {}\n")
            .unwrap();

        let dest = dir.path().join("tree");
        Recipe::load(recipe.path())
            .unwrap()
            .rebuild(&archive, &dest)
            .unwrap();

        assert_eq!(
            files_under(&dest),
            [
                "build.c",
                "cabin.toml",
                "include/lib.h",
                "patches/two.patch",
                "src/lib.c"
            ]
        );
        assert_eq!(
            fs::read_to_string(dest.join("src/lib.c")).unwrap(),
            "int lib(void) { return 2; }\n"
        );
        assert_eq!(
            fs::read_to_string(dest.join("cabin.toml")).unwrap(),
            manifest
        );
        assert!(!dir.path().join("tree.upstream").exists());
    }

    #[test]
    fn a_respelled_manifest_is_not_the_recipes() {
        let recipe = TempDir::new().unwrap();
        recipe
            .child("Cabin.toml")
            .write_str(&manifest(&"0".repeat(64), ""))
            .unwrap();
        let result = Recipe::load(recipe.path());
        assert_matches!(result, Err(RecipeError::Manifest { .. }));
    }

    /// A root build script that the upstream archive ships, or that a
    /// patch or an `empty-files` entry creates, is not the recipe's.
    #[test]
    fn a_build_script_the_recipe_does_not_hold_is_refused() {
        let dir = TempDir::new().unwrap();
        let archive = dir.path().join("lib.tar.gz");
        let mut upstream = UPSTREAM.to_vec();
        upstream.push(("build.cpp", "int main() {}\n"));
        let checksum = upstream_archive(&archive, &upstream);
        let recipe = dir.child("recipe");
        recipe
            .child("cabin.toml")
            .write_str(&manifest(&checksum, ""))
            .unwrap();

        let result = Recipe::load(recipe.path())
            .unwrap()
            .rebuild(&archive, &dir.path().join("tree"));
        assert_matches!(result, Err(RecipeError::UpstreamBuildScript("build.cpp")));

        let checksum = upstream_archive(&archive, &UPSTREAM);
        let manifest = manifest(&checksum, "").replace(
            "strip-prefix = \"lib-1.0\"\n",
            "strip-prefix = \"lib-1.0\"\nempty-files = [\"build.c\"]\n",
        );
        recipe.child("cabin.toml").write_str(&manifest).unwrap();
        let result = Recipe::load(recipe.path())
            .unwrap()
            .rebuild(&archive, &dir.path().join("tree2"));
        assert_matches!(result, Err(RecipeError::UpstreamBuildScript("build.c")));
    }

    /// The manifest replaces a root `cabin.toml` the upstream archive
    /// ships; where the archive holds another spelling of the name or
    /// a directory there, a filesystem that ignores case would build
    /// another tree, so every host refuses.
    #[test]
    fn an_upstream_entry_in_the_manifests_place_is_refused() {
        let dir = TempDir::new().unwrap();
        let rebuild = |name: &str, extra: (&str, &str)| {
            let archive = dir.path().join(format!("{name}.tar.gz"));
            let mut upstream = UPSTREAM.to_vec();
            upstream.push(extra);
            let checksum = upstream_archive(&archive, &upstream);
            let recipe = dir.child(format!("{name}-recipe"));
            recipe
                .child("cabin.toml")
                .write_str(&manifest(&checksum, ""))
                .unwrap();
            Recipe::load(recipe.path())
                .unwrap()
                .rebuild(&archive, &dir.path().join(format!("{name}-tree")))
        };
        rebuild("replaced", ("cabin.toml", "upstream's own\n")).unwrap();
        for (name, extra) in [
            ("respelled", ("Cabin.toml", "upstream's own\n")),
            ("directory", ("cabin.toml/notes.txt", "a directory\n")),
        ] {
            let result = rebuild(name, extra);
            assert_matches!(
                result,
                Err(RecipeError::Materialize(MaterializeError::Defect(
                    MaterializeDefect::ArchiveInvalid(Some("file set"))
                ))),
                "{name}: {result:?}"
            );
        }
    }

    /// The cap covers what a recipe adds on top of the upstream tree:
    /// here 81 upstream chains of 122 directories stay under it, and
    /// the 121 of an empty file's chain pass it.
    #[test]
    fn a_tree_over_the_directory_cap_is_refused() {
        let dir = TempDir::new().unwrap();
        let archive = dir.path().join("lib.tar.gz");
        let deep = "/d".repeat(121);
        let names: Vec<String> = (0..81).map(|i| format!("{i}{deep}/f")).collect();
        let mut files: Vec<(&str, &str)> = UPSTREAM.to_vec();
        files.extend(names.iter().map(|name| (name.as_str(), "")));
        let checksum = upstream_archive(&archive, &files);
        let added = format!("x{}/f", "/d".repeat(120));
        let recipe = dir.child("recipe");
        recipe
            .child("cabin.toml")
            .write_str(&manifest(&checksum, "").replace(
                "strip-prefix = \"lib-1.0\"\n",
                &format!("strip-prefix = \"lib-1.0\"\nempty-files = [\"{added}\"]\n"),
            ))
            .unwrap();

        let result = Recipe::load(recipe.path())
            .unwrap()
            .rebuild(&archive, &dir.path().join("tree"));
        assert_matches!(result, Err(RecipeError::TooManyDirectories));
    }

    /// The checks packaging runs hold for the rebuilt tree: here a
    /// declared source the upstream archive does not contain.
    #[test]
    fn a_declared_source_the_tree_lacks_is_refused() {
        let dir = TempDir::new().unwrap();
        let archive = dir.path().join("lib.tar.gz");
        let checksum = upstream_archive(
            &archive,
            &[
                ("src/other.c", "int other;\n"),
                ("include/lib.h", "int lib(void);\n"),
            ],
        );
        let recipe = dir.child("recipe");
        recipe
            .child("cabin.toml")
            .write_str(&manifest(&checksum, ""))
            .unwrap();

        let result = Recipe::load(recipe.path())
            .unwrap()
            .rebuild(&archive, &dir.path().join("tree"));
        assert_matches!(
            result,
            Err(RecipeError::Package(
                cabin_package::PackageError::SourceMissing { .. }
            ))
        );
    }
}
