//! What `pkg-config` makes of an installed library's file.
//!
//! In a process of its own: until a child runs its program, it holds the
//! files its parent had open, such as the lock another test took on its
//! root.
#![cfg(unix)]

use std::process::Command;

use assert_fs::TempDir;
use assert_fs::prelude::*;
use cabin_build::LibraryExport;
use cabin_install::{library, metadata, modules};

/// With this `Libs`, pkgconf takes a second `-weak_framework` option for
/// a repeated flag.
#[test]
fn pkg_config_keeps_every_weak_framework() {
    let export = LibraryExport {
        own_file: false,
        modules: Vec::new(),
        libraries: vec!["/b/libgreet.a".into(), "/b/dep/libbase.a".into()],
        include_dirs: Vec::new(),
        defines: vec!["GREETING=\"hi; you\"".to_owned(), "PLAIN".to_owned()],
        link_libs: vec!["m".to_owned()],
        frameworks: Vec::new(),
        weak_frameworks: vec!["CoreHaptics".to_owned(), "Metal".to_owned()],
        objective_c: Some("-Wl,-ObjC"),
        c_standard: Some(cabin_core::CStandard::C11),
        cxx_standard: None,
        links_cxx: true,
        shared_libraries: Vec::new(),
        shared: false,
    };
    let package = cabin_core::PackageName::new("acme/greet").unwrap();
    let version = semver::Version::parse("1.2.3-rc.1").unwrap();
    let libraries = modules::collect(
        vec![("headers", &export)],
        &[],
        &[],
        &mut library::Files::default(),
        &|_, _| unreachable!("no module to scan"),
    );
    let files = metadata::files(&package, &version, &libraries.unwrap(), true).unwrap();
    let (path, text) = &files[0];
    let root = TempDir::new().unwrap();
    root.child(path).write_str(text).unwrap();
    let asked = Command::new("pkg-config")
        .args(["--libs", "greet-headers"])
        .env("PKG_CONFIG_PATH", root.path().join("lib/pkgconfig"))
        .output();
    let Ok(answer) = asked else {
        eprintln!("skipping: pkg-config is not on PATH");
        return;
    };
    let flags = String::from_utf8_lossy(&answer.stdout);
    let expected = "-Wl,-weak_framework,CoreHaptics -Wl,-weak_framework,Metal";
    assert!(flags.contains(expected), "{answer:?}");
}
