use std::assert_matches;
use std::sync::mpsc;
use std::time::Duration;

use assert_fs::TempDir;
use assert_fs::prelude::*;

use super::*;

fn package(name: &str) -> Package {
    Package {
        name: name.to_owned(),
        version: "1.0.0".to_owned(),
        source: Source::Path("src".into()),
        features: Vec::new(),
        profile: "release".to_owned(),
        toolchain: Toolchain {
            compiler: "clang".to_owned(),
            version: None,
        },
        dependencies: Vec::new(),
        runtime_libraries: Vec::new(),
        files: Vec::new(),
    }
}

/// A built file holding `contents`, to install as `name` in `bin/`.
fn built(dir: &TempDir, name: &str, contents: &str) -> (String, PathBuf) {
    let file = dir.child("built").child(contents);
    file.write_str(contents).unwrap();
    (format!("bin/{name}"), file.to_path_buf())
}

fn never_waits() {
    panic!("nothing else holds the root");
}

/// Each package with the files it owns.
fn owners(root: &Root) -> Vec<(String, Vec<String>)> {
    root.packages()
        .unwrap()
        .into_iter()
        .map(|p| (p.name, p.files.into_iter().map(|f| f.path).collect()))
        .collect()
}

fn read(root: &Root, name: &str) -> String {
    fs::read_to_string(root.bin().join(name)).unwrap()
}

/// `Tool` and `tool` are one file where the file system ignores case,
/// so no root gets both.
#[test]
fn a_name_differing_only_in_case_is_refused() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let install = |package: &str, names: &[&str]| {
        let files: Vec<_> = names.iter().map(|name| built(&dir, name, name)).collect();
        root.install(self::package(package), &files, true, never_waits)
    };
    install("a", &["Tool"]).unwrap();
    let cases = [
        ("a", &["tool"][..]),
        ("b", &["TOOL"]),
        ("c", &["x", "X"]),
        ("d", &["Ä", "ä"]),
    ];
    for (package, names) in cases {
        let refused = install(package, names).unwrap_err();
        assert_matches!(refused, Error::Case { .. }, "{refused}");
    }
    assert_eq!(
        owners(&root),
        [("a".to_owned(), vec!["bin/Tool".to_owned()])]
    );
    assert_eq!(read(&root, "Tool"), "Tool");
}

#[test]
fn a_directory_in_the_way_is_never_replaced() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let kept = root.bin().join("tool/settings");
    fs::create_dir_all(kept.parent().unwrap()).unwrap();
    fs::write(&kept, "the user's").unwrap();

    root.install(
        package("a"),
        &[built(&dir, "tool", "a's")],
        true,
        never_waits,
    )
    .unwrap_err();
    assert_eq!(fs::read_to_string(kept).unwrap(), "the user's");
}

#[test]
fn a_name_in_use_is_refused_unless_forced() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    root.install(
        package("a"),
        &[built(&dir, "tool", "a's")],
        false,
        never_waits,
    )
    .unwrap();
    fs::write(root.bin().join("stray"), "the user's").unwrap();

    let files = [
        built(&dir, "tool", "b's tool"),
        built(&dir, "stray", "b's stray"),
        built(&dir, "new", "b's new"),
    ];
    let refused = root
        .install(package("b"), &files, false, never_waits)
        .unwrap_err();
    let Error::Collision { files: taken, .. } = refused else {
        panic!("{refused}");
    };
    assert_eq!(
        taken,
        [
            ("bin/tool".to_owned(), Some("a".to_owned())),
            ("bin/stray".to_owned(), None)
        ]
    );
    assert_eq!(read(&root, "tool"), "a's");
    assert_eq!(read(&root, "stray"), "the user's");
    assert!(!root.bin().join("new").exists());
    assert_eq!(
        owners(&root),
        [("a".to_owned(), vec!["bin/tool".to_owned()])]
    );

    let done = root
        .install(package("b"), &files, true, never_waits)
        .unwrap();
    assert_eq!(done.replaced, ["bin/tool", "bin/stray"]);
    assert_eq!(done.added, ["bin/new"]);
    assert_eq!(read(&root, "tool"), "b's tool");
    assert_eq!(read(&root, "stray"), "b's stray");
    // `a` owned nothing else, so it is no longer installed.
    assert_eq!(
        owners(&root),
        [(
            "b".to_owned(),
            vec![
                "bin/new".to_owned(),
                "bin/stray".to_owned(),
                "bin/tool".to_owned()
            ]
        )]
    );
}

#[test]
fn forcing_one_path_preserves_the_previous_owners_other_files() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let files = [
        built(&dir, "tool", "original"),
        built(&dir, "helper", "keep"),
    ];
    root.install(package("a"), &files, false, never_waits)
        .unwrap();
    assert_eq!(
        owners(&root),
        [(
            "a".to_owned(),
            vec!["bin/helper".to_owned(), "bin/tool".to_owned()]
        )]
    );
    let replacement = [built(&dir, "tool", "replacement")];
    let done = root
        .install(package("b"), &replacement, true, never_waits)
        .unwrap();
    assert_eq!(done.replaced, ["bin/tool"]);
    assert_eq!(
        owners(&root),
        [
            ("a".to_owned(), vec!["bin/helper".to_owned()]),
            ("b".to_owned(), vec!["bin/tool".to_owned()]),
        ]
    );
    assert_eq!(read(&root, "helper"), "keep");
    assert_eq!(
        root.uninstall("a", &[], never_waits).unwrap(),
        ["bin/helper"]
    );
    assert!(!root.bin().join("helper").exists());
    assert_eq!(read(&root, "tool"), "replacement");
    assert_eq!(root.uninstall("b", &[], never_waits).unwrap(), ["bin/tool"]);
    assert!(!root.bin().join("tool").exists());
    assert!(owners(&root).is_empty());
}

#[test]
fn installing_a_package_again_replaces_its_installation() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let first = [
        built(&dir, "kept", "kept 1"),
        built(&dir, "dropped", "dropped 1"),
        built(&dir, "edited", "edited 1"),
    ];
    root.install(package("a"), &first, false, never_waits)
        .unwrap();
    fs::write(root.bin().join("edited"), "the user's").unwrap();
    // What a change cut short left behind.
    let leftover = root.state().join("tmp/0/old-0");
    fs::create_dir_all(leftover.parent().unwrap()).unwrap();
    fs::write(&leftover, "stale").unwrap();

    let done = root
        .install(
            package("a"),
            &[built(&dir, "kept", "kept 2")],
            false,
            never_waits,
        )
        .unwrap();
    assert_eq!(
        done,
        Installed {
            added: Vec::new(),
            replaced: vec!["bin/kept".to_owned()],
            removed: vec!["bin/dropped".to_owned()],
            left: vec!["bin/edited".to_owned()],
        }
    );
    assert_eq!(read(&root, "kept"), "kept 2");
    assert!(!root.bin().join("dropped").exists());
    assert_eq!(read(&root, "edited"), "the user's");
    assert_eq!(
        owners(&root),
        [("a".to_owned(), vec!["bin/kept".to_owned()])]
    );
    assert!(!root.state().join("tmp").exists());
}

#[test]
fn uninstall_removes_only_the_files_cabin_installed() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let files = [built(&dir, "one", "one"), built(&dir, "two", "two")];
    root.install(package("a"), &files, false, never_waits)
        .unwrap();
    fs::write(root.bin().join("two"), "the user's").unwrap();

    let refused = root.uninstall("a", &[], never_waits).unwrap_err();
    let Error::Modified(changed) = refused else {
        panic!("{refused}");
    };
    assert_eq!(changed, [root.bin().join("two")]);
    assert_eq!(read(&root, "one"), "one");
    assert_eq!(owners(&root).len(), 1);

    let unknown = root
        .uninstall("a", &["bin/three".to_owned()], never_waits)
        .unwrap_err();
    assert_matches!(unknown, Error::NotOwned { .. }, "{unknown}");

    let removed = root
        .uninstall("a", &["bin/one".to_owned()], never_waits)
        .unwrap();
    assert_eq!(removed, ["bin/one"]);
    assert!(!root.bin().join("one").exists());
    assert_eq!(
        owners(&root),
        [("a".to_owned(), vec!["bin/two".to_owned()])]
    );

    // A file the user deleted is no reason to keep the package.
    fs::remove_file(root.bin().join("two")).unwrap();
    assert_eq!(root.uninstall("a", &[], never_waits).unwrap(), ["bin/two"]);
    assert_eq!(owners(&root), []);
    let gone = root.uninstall("a", &[], never_waits).unwrap_err();
    assert_matches!(gone, Error::NotInstalled(_), "{gone}");
}

#[test]
fn a_change_that_fails_puts_every_file_back() {
    let dir = TempDir::new().unwrap();
    let (bin, tmp) = (dir.child("bin"), dir.child("tmp"));
    bin.child("replaced").write_str("old").unwrap();
    bin.child("removed").write_str("old").unwrap();
    bin.child("nested/file").write_str("old").unwrap();
    bin.child("a/b/replaced").write_str("old").unwrap();
    for new in ["new-0", "new-1", "new-2", "new-3"] {
        tmp.child(new).write_str("new").unwrap();
    }

    // One goes where the change makes a directory, and one into a
    // directory that is empty while the change is undone.
    let failed = swap(
        bin.path(),
        tmp.path(),
        &["replaced", "removed", "nested/file", "a/b/replaced"],
        &[
            (tmp.path().join("new-0"), "replaced"),
            (tmp.path().join("new-1"), "added"),
            (tmp.path().join("new-2"), "nested/file/below"),
            (tmp.path().join("new-3"), "a/b/replaced"),
        ],
        || {
            Err(Error::NotInstalled(
                "the record could not be written".to_owned(),
            ))
        },
    );
    assert!(failed.is_err());
    bin.child("replaced").assert("old");
    bin.child("removed").assert("old");
    bin.child("nested/file").assert("old");
    bin.child("a/b/replaced").assert("old");
    bin.child("added").assert(predicates::path::missing());
}

#[test]
fn a_failed_installation_leaves_no_copies() {
    let dir = TempDir::new().unwrap();
    let state = dir.child("root/.cabin-install/tmp");
    let root = Root::new(dir.path().join("root"));
    let tool = built(&dir, "tool", "a's");
    let missing = ("bin/missing".to_owned(), dir.path().join("missing"));
    (root.install(package("a"), &[tool.clone(), missing], false, never_waits)).unwrap_err();
    assert_eq!(fs::read_dir(state.path()).unwrap().count(), 0);

    // `bin` cannot become a directory.
    dir.child("root/bin").write_str("a file").unwrap();
    (root.install(package("a"), &[tool], false, never_waits)).unwrap_err();
    assert_eq!(fs::read_dir(state.path()).unwrap().count(), 0);
}

#[test]
fn a_change_waits_for_the_one_before_it() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let file = built(&dir, "tool", "tool");
    let held = root.lock(never_waits).unwrap();
    let (waiting, waited) = mpsc::channel();
    std::thread::scope(|scope| {
        let install = scope
            .spawn(|| root.install(package("a"), &[file], false, || waiting.send(()).unwrap()));
        waited.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(owners(&root), []);
        drop(held);
        install.join().unwrap().unwrap();
    });
    assert_eq!(
        owners(&root),
        [("a".to_owned(), vec!["bin/tool".to_owned()])]
    );
}

/// A package owns files anywhere in the root but in Cabin's own
/// directory, and a directory below the root's own lasts as long as a
/// file in it.
#[test]
fn files_outside_bin_are_installed_and_their_directories_removed_with_them() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let source = built(&dir, "x", "contents").1;
    let file = |path: &str| (path.to_owned(), source.clone());
    for outside in [
        "../escaped",
        "/absolute",
        "include/../../escaped",
        ".cabin-install/installs.json",
        "./.cabin-install/tmp/header.h",
        ".CABIN-INSTALL/tmp/header.h",
        "share/doc",
        "bin",
        "",
    ] {
        let refused = root
            .install(package("z"), &[file(outside)], true, never_waits)
            .unwrap_err();
        assert_matches!(refused, Error::Outside(_), "{outside}: {refused}");
    }
    assert!(!dir.child("escaped").exists());

    let files = [file("lib/libz.a"), file("include/z/z.h")];
    root.install(package("z"), &files, false, never_waits)
        .unwrap();
    root.install(package("y"), &[file("include/y.h")], false, never_waits)
        .unwrap();
    let header = root.dir().join("include/z/z.h");
    assert_eq!(fs::read_to_string(&header).unwrap(), "contents");

    root.uninstall("z", &[], never_waits).unwrap();
    assert!(!root.dir().join("lib/libz.a").exists());
    assert!(!root.dir().join("include/z").exists());
    assert!(root.dir().join("include/y.h").exists());
}

#[test]
fn a_newer_record_stops_changes_even_with_force() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let files = [built(&dir, "tool", "original")];
    root.install(package("a"), &files, false, never_waits)
        .unwrap();

    let path = root.record();
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["version"] = serde_json::json!(RECORD_VERSION + 1);
    let bytes = serde_json::to_vec(&record).unwrap();
    fs::write(&path, &bytes).unwrap();

    let replacement = [built(&dir, "tool", "replacement")];
    for err in [
        root.packages().unwrap_err(),
        root.install(package("b"), &replacement, true, never_waits)
            .unwrap_err(),
        root.uninstall("a", &[], never_waits).unwrap_err(),
    ] {
        assert_matches!(
            err,
            Error::Record { path: bad, reason }
                if bad == path && reason == format!("it is version {}, not {RECORD_VERSION}", RECORD_VERSION + 1)
        );
    }
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(read(&root, "tool"), "original");
}

/// A version 1 record named the files in `bin/` alone.
#[test]
fn a_version_1_record_is_read() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().to_owned());
    dir.child(".cabin-install/installs.json")
        .write_str(
            r#"{
  "version": 1,
  "packages": [
    {
      "name": "a",
      "version": "1.0.0",
      "source": { "path": "src" },
      "features": [],
      "profile": "release",
      "toolchain": { "compiler": "clang", "version": null },
      "dependencies": [],
      "binaries": [{ "name": "tool", "sha256": "00" }]
    }
  ]
}
"#,
        )
        .unwrap();
    assert_eq!(
        owners(&root),
        [("a".to_owned(), vec!["bin/tool".to_owned()])]
    );
}

#[test]
fn a_record_naming_a_path_no_package_may_own_is_refused() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let files = [built(&dir, "tool", "contents")];
    root.install(package("a"), &files, false, never_waits)
        .unwrap();
    // The hash in the record matches this file's.
    let outside = dir.child("outside");
    outside.write_str("contents").unwrap();
    let record = fs::read_to_string(root.record()).unwrap();
    fs::write(root.record(), record.replace("bin/tool", "../outside")).unwrap();

    let refused = root.uninstall("a", &[], never_waits).unwrap_err();
    assert_matches!(refused, Error::Record { .. }, "{refused}");
    let refused = root
        .install(package("a"), &[], false, never_waits)
        .unwrap_err();
    assert_matches!(refused, Error::Record { .. }, "{refused}");
    outside.assert("contents");
}

/// Opening a FIFO to write waits for a reader that never comes.
#[cfg(unix)]
#[test]
fn a_fifo_in_place_of_the_lock_is_refused() {
    use std::os::unix::ffi::OsStrExt as _;

    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let lock = root.dir().join(".cabin-install/lock");
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    // Not with `mkfifo(1)`: until it runs, a new process has a copy of
    // every open file, and so keeps the locks the other tests let go.
    let path = std::ffi::CString::new(lock.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let refused = root
        .install(package("a"), &[], false, never_waits)
        .unwrap_err();
    assert_matches!(refused, Error::Io { path, .. } if path == lock);
}

#[cfg(unix)]
#[test]
fn a_link_below_the_root_is_not_followed() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new().unwrap();
    let elsewhere = dir.child("elsewhere");
    elsewhere.child("tmp/kept").write_str("contents").unwrap();
    let file = |name: &str| (name.to_owned(), built(&dir, "tool", "contents").1);

    // At a directory of package files, however deep.
    for (link, name) in [("bin", "bin/tool"), ("include/a", "include/a/b/c.h")] {
        let root = Root::new(dir.path().join(name.replace('/', "-")));
        let at = root.dir().join(link);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        symlink(elsewhere.path(), &at).unwrap();
        let refused = root
            .install(package("a"), &[file(name)], true, never_waits)
            .unwrap_err();
        assert_matches!(refused, Error::LinkInRoot(found) if found == at);

        // And where an installed file's directory became one.
        fs::remove_file(&at).unwrap();
        root.install(package("a"), &[file(name)], false, never_waits)
            .unwrap();
        fs::rename(&at, at.with_extension("moved")).unwrap();
        symlink(at.with_extension("moved"), &at).unwrap();
        let refused = root.uninstall("a", &[], never_waits).unwrap_err();
        assert_matches!(refused, Error::LinkInRoot(found) if found == at);
        assert!(root.dir().join(name).exists());
    }

    // At Cabin's own directory and what it opens there.
    for link in [
        ".cabin-install",
        ".cabin-install/lock",
        ".cabin-install/tmp",
    ] {
        let root = Root::new(dir.path().join(link.replace('/', "-")));
        let at = root.dir().join(link);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        symlink(elsewhere.path(), &at).unwrap();
        let refused = root
            .install(package("a"), &[file("bin/tool")], false, never_waits)
            .unwrap_err();
        assert_matches!(refused, Error::LinkInRoot(found) if found == at);
    }
    elsewhere.child("tmp/kept").assert("contents");
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 1);

    // The root itself is the user's to choose.
    let link = dir.path().join("root-link");
    fs::create_dir(dir.path().join("real")).unwrap();
    symlink(dir.path().join("real"), &link).unwrap();
    let root = Root::new(link);
    root.install(package("a"), &[file("bin/tool")], false, never_waits)
        .unwrap();
    root.uninstall("a", &[], never_waits).unwrap();
}

#[cfg(unix)]
#[test]
fn a_link_in_an_installed_file_s_place_counts_as_a_change() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let files = [built(&dir, "tool", "contents")];
    root.install(package("a"), &files, false, never_waits)
        .unwrap();
    // The same bytes, but not the file Cabin put there.
    fs::remove_file(root.bin().join("tool")).unwrap();
    std::os::unix::fs::symlink(&files[0].1, root.bin().join("tool")).unwrap();
    let refused = root.uninstall("a", &[], never_waits).unwrap_err();
    assert_matches!(refused, Error::Modified(_), "{refused}");
}

#[test]
fn a_record_that_spells_a_path_another_way_is_refused() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let files = [built(&dir, "tool", "contents")];
    root.install(package("a"), &files, false, never_waits)
        .unwrap();
    let record = fs::read_to_string(root.record()).unwrap();
    for spelling in ["bin/tool/", "bin//tool", "bin/./tool"] {
        fs::write(root.record(), record.replace("bin/tool", spelling)).unwrap();
        let refused = root.uninstall("a", &[], never_waits).unwrap_err();
        assert_matches!(refused, Error::Record { .. }, "{spelling}: {refused}");
    }
}

#[test]
fn a_directory_in_an_installed_file_s_place_stays_whatever_is_recorded() {
    let dir = TempDir::new().unwrap();
    let root = Root::new(dir.path().join("root"));
    let files = [built(&dir, "tool", "contents")];
    root.install(package("a"), &files, false, never_waits)
        .unwrap();
    let sha256 = root.packages().unwrap()[0].files[0].sha256.clone();
    let record = fs::read_to_string(root.record()).unwrap();
    fs::write(root.record(), record.replace(&sha256, "")).unwrap();
    fs::remove_file(root.bin().join("tool")).unwrap();
    let kept = dir.child("root/bin/tool/kept");
    kept.write_str("contents").unwrap();

    let refused = root.uninstall("a", &[], never_waits).unwrap_err();
    assert_matches!(refused, Error::Modified(_), "{refused}");
    let done = root.install(package("a"), &[], false, never_waits).unwrap();
    assert_eq!(done.left, ["bin/tool"]);
    kept.assert("contents");
}
