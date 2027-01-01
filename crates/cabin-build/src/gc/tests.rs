use std::assert_matches;
use std::path::Path;

use assert_fs::TempDir;
use assert_fs::prelude::*;
use camino::Utf8PathBuf;
use predicates::prelude::*;

use super::*;

const DAY: u64 = 20_000;

struct Fixture {
    tmp: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        tmp.child("ws").create_dir_all().unwrap();
        tmp.child("build").create_dir_all().unwrap();
        Self { tmp }
    }

    fn build_dir(&self) -> PathBuf {
        self.tmp.child("build").to_path_buf()
    }

    fn file(&self, rel: &str) -> assert_fs::fixture::ChildPath {
        self.tmp.child("build").child(rel)
    }

    /// Write each product and record its use on `day`; returns whether
    /// a collection is due.
    fn build(&self, day: u64, products: &[&str]) -> bool {
        let paths: Vec<Utf8PathBuf> = products
            .iter()
            .map(|rel| {
                self.file(rel).write_str(rel).unwrap();
                Utf8PathBuf::from_path_buf(self.file(rel).to_path_buf()).unwrap()
            })
            .collect();
        record_use(
            &self.build_dir(),
            paths.iter().map(Utf8PathBuf::as_path),
            day,
        )
        .unwrap()
    }

    fn collect(&self, policy: Policy, dry_run: bool) -> CollectReport {
        self.try_collect(policy, dry_run, None).unwrap()
    }

    fn try_collect(
        &self,
        policy: Policy,
        dry_run: bool,
        time_limit: Option<Duration>,
    ) -> Result<CollectReport, GcError> {
        collect(&CollectRequest {
            build_dir: &self.build_dir(),
            workspace_root: &self.tmp.child("ws"),
            package_roots: &[],
            protected_source_paths: &[],
            policy,
            dry_run,
            time_limit,
        })
    }

    fn collected(&self, report: &CollectReport) -> Vec<String> {
        report
            .collected
            .iter()
            .map(|c| {
                let rel = c.path.strip_prefix(self.build_dir()).unwrap();
                rel.to_str().unwrap().replace('\\', "/")
            })
            .collect()
    }
}

fn max_age(days: u32) -> Policy {
    Policy {
        max_age: NonZeroU32::new(days).unwrap(),
        max_size: None,
    }
}

/// Record a use on each of `days` active days, starting the day after
/// `from`, of `products`; returns the last day.
fn work_days(fx: &Fixture, from: u64, days: u64, products: &[&str]) -> u64 {
    for day in from + 1..=from + days {
        fx.build(day, products);
    }
    from + days
}

const OLD_OBJ: &str = "dev/packages/app/obj/app/src/old.cc.o";
const NEW_OBJ: &str = "dev/packages/app/obj/app/src/new.cc.o";
const APP: &str = "dev/packages/app/app";

#[test]
fn unused_products_go_once_older_than_max_age_and_used_ones_stay() {
    let fx = Fixture::new();
    fx.build(DAY, &[OLD_OBJ, APP]);
    // `old.cc` was renamed: later builds use only the new object.
    let day = work_days(&fx, DAY, 2, &[NEW_OBJ, APP]);
    fx.file("dev/packages/app/obj/app/src/notes.txt")
        .write_str("not Cabin's")
        .unwrap();

    // Two active days since its last use: kept by a two-day policy.
    assert!(fx.collect(max_age(2), false).collected.is_empty());
    fx.file(OLD_OBJ).assert(predicate::path::exists());

    work_days(&fx, day, 1, &[NEW_OBJ, APP]);
    let report = fx.collect(max_age(2), false);
    assert_eq!(fx.collected(&report), [OLD_OBJ]);
    assert_eq!(
        report.collected[0].reason,
        Reason::Unused { days: 3 },
        "used on index 1, now index 4"
    );
    assert_eq!(report.collected_bytes(), OLD_OBJ.len() as u64);
    fx.file(OLD_OBJ).assert(predicate::path::missing());
    fx.file(NEW_OBJ).assert(predicate::path::exists());
    fx.file(APP).assert(predicate::path::exists());
    // A file no plan declared is never touched.
    fx.file("dev/packages/app/obj/app/src/notes.txt")
        .assert(predicate::path::exists());
}

#[test]
fn absence_from_a_partial_plan_does_not_collect_a_product() {
    let fx = Fixture::new();
    let lib = "dev/packages/lib/liblib.a";
    fx.build(DAY, &[lib, APP]);
    // `cabin build -p app`-style plans alternate with full ones.
    let day = work_days(&fx, DAY, 3, &[APP]);
    fx.build(day + 1, &[lib, APP]);
    work_days(&fx, day + 1, 3, &[APP]);
    assert!(fx.collect(max_age(3), false).collected.is_empty());
    fx.file(lib).assert(predicate::path::exists());
}

#[test]
fn idle_days_and_clock_jumps_age_nothing() {
    let fx = Fixture::new();
    fx.build(DAY, &[OLD_OBJ]);
    // A month off, then a clock briefly set years ahead and back.
    fx.build(DAY + 30, &[APP]);
    fx.build(DAY + 4000, &[APP]);
    fx.build(DAY + 31, &[APP]);
    let report = fx.collect(max_age(2), false);
    assert!(report.collected.is_empty(), "only two active days passed");
    fx.file(OLD_OBJ).assert(predicate::path::exists());
}

#[test]
fn the_count_of_active_days_stops_at_its_last_value() {
    let fx = Fixture::new();
    fx.build(DAY, &[OLD_OBJ]);
    let state = fx.build_dir().join(CATALOG_DIR).join(STATE_FILE);
    store(
        &state,
        &State {
            version: FORMAT_VERSION,
            day: DAY,
            index: u64::MAX - 1,
            collected: u64::MAX - 1,
            plans: Vec::new(),
        },
    )
    .unwrap();
    assert!(fx.build(DAY + 1, &[NEW_OBJ]));
    assert_eq!(fx.collected(&fx.collect(max_age(1), false)), [OLD_OBJ]);
    assert!(!fx.build(DAY + 2, &[APP]));
    assert!(!fx.build(DAY + 3, &[APP]));
    assert!(fx.collect(max_age(1), false).collected.is_empty());
    fx.file(NEW_OBJ).assert(predicate::path::exists());
    let Ok(Loaded::Ok(state)) = load::<State>(&state) else {
        panic!("the state cannot be read");
    };
    assert_eq!(state.index, u64::MAX);
}

#[test]
fn a_spelling_that_differs_only_in_case_counts_as_used() {
    let fx = Fixture::new();
    let old = "dev/packages/app/obj/app/src/Util.cc.o";
    let new = "dev/packages/app/obj/app/src/util.cc.o";
    fx.build(DAY, &[old]);
    // `Util.cc` became `util.cc`; on a case-insensitive file system
    // both spellings name one file.
    work_days(&fx, DAY, 2, &[new]);
    assert!(fx.collect(max_age(1), false).collected.is_empty());
    fx.file(new).assert(predicate::path::exists());
}

#[test]
fn unicode_aliases_share_the_latest_use_and_one_size() {
    for (old, new) in [
        ("dev/obj/caf\u{e9}.c.o", "dev/obj/cafe\u{301}.c.o"),
        ("dev/obj/\u{3c2}.cpp.o", "dev/obj/\u{3c3}.cpp.o"),
        ("dev/obj/x.c.o", "dev/obj/x\u{200c}.c.o"),
    ] {
        let fx = Fixture::new();
        fx.build(DAY, &[old]);
        let alias = fx.file(new).exists();
        work_days(&fx, DAY, 2, &[new]);
        let expected: Vec<_> = (!alias).then_some(old).into_iter().collect();
        assert_eq!(fx.collected(&fx.collect(max_age(1), true)), expected);
        for dry_run in [true, false] {
            let report = fx.collect(
                Policy {
                    max_size: Some(0),
                    ..max_age(30)
                },
                dry_run,
            );
            assert_eq!(fx.collected(&report), expected);
            assert_eq!(report.retained_bytes, Some(new.len() as u64));
            fx.file(new).assert(new);
        }
    }
}

#[test]
fn expired_aliases_are_removed_together_and_previewed_once_per_file() {
    for (old, new) in [
        ("dev/obj/caf\u{e9}.c.o", "dev/obj/cafe\u{301}.c.o"),
        ("dev/obj/Util.cc.o", "dev/obj/util.cc.o"),
        ("dev/obj/\u{131}.cpp.o", "dev/obj/i.cpp.o"),
    ] {
        let fx = Fixture::new();
        fx.build(DAY, &[old]);
        let files = if fx.file(new).exists() { 1 } else { 2 };
        fx.build(DAY, &[new]);
        work_days(&fx, DAY, 2, &[APP]);
        let policy = Policy {
            max_size: Some(0),
            ..max_age(30)
        };
        let preview = fx.collect(policy, true);
        assert_eq!(preview.collected.len(), files);
        let expired = fx.collect(max_age(1), true);
        assert_eq!(fx.collected(&expired), fx.collected(&preview));

        let actual = fx.collect(policy, false);
        assert_eq!(fx.collected(&actual), fx.collected(&preview));
        assert_eq!(actual.retained_bytes, Some(APP.len() as u64));
        fx.file(old).assert(predicate::path::missing());
        fx.file(new).assert(predicate::path::missing());
        assert!(fx.collect(policy, false).collected.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn a_second_link_cannot_split_a_case_group() {
    let fx = Fixture::new();
    let old = "dev/obj/foo.C.o";
    let new = "dev/obj/foo.c.o";
    let link = "dev/obj/a.cpp.o";
    fx.build(DAY, &[old, link]);
    work_days(&fx, DAY, 2, &[new]);
    fs::remove_file(fx.file(link)).unwrap();
    fs::hard_link(fx.file(new), fx.file(link)).unwrap();
    let policy = Policy {
        max_size: Some(u64::MAX),
        ..max_age(1)
    };
    assert!(fx.collect(policy, false).collected.is_empty());
    fx.file(old).assert(predicate::path::exists());
    fx.file(new).assert(new);
}

#[cfg(unix)]
#[test]
fn a_hard_link_elsewhere_does_not_duplicate_a_preview() {
    let fx = Fixture::new();
    let old = "dev/obj/Util.c.o";
    let new = "dev/obj/util.c.o";
    fx.build(DAY, &[old]);
    let files = if fx.file(new).exists() { 1 } else { 2 };
    fx.build(DAY, &[new]);
    fs::hard_link(fx.file(old), fx.tmp.child("untracked")).unwrap();
    work_days(&fx, DAY, 2, &[APP]);
    assert_eq!(fx.collect(max_age(1), true).collected.len(), files);
    assert_eq!(fx.collect(max_age(1), false).collected.len(), files);
    fx.tmp.child("untracked").assert(predicate::path::exists());
}

#[cfg(unix)]
#[test]
fn a_preview_distinguishes_hard_links_with_similar_names() {
    let fx = Fixture::new();
    let old = "dev/obj/i.c.o";
    let renamed = "dev/obj/I.c.o";
    let other = "dev/obj/\u{131}.c.o";
    fx.build(DAY, &[old]);
    if fx.file(other).exists() {
        return;
    }
    fs::hard_link(fx.file(old), fx.file(other)).unwrap();
    fx.build(DAY, &[other, renamed]);
    work_days(&fx, DAY, 2, &[APP]);
    let names: Vec<_> = fs::read_dir(fx.file("dev/obj"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    let canonical = fx.file(renamed).canonicalize().unwrap();
    let preview = fx.try_collect(max_age(1), true, None);
    let actual = fx.collect(max_age(1), false);
    assert_eq!(actual.collected.len(), names.len());
    if names
        .iter()
        .any(|name| name == canonical.file_name().unwrap())
    {
        assert_eq!(fx.collected(&preview.unwrap()), fx.collected(&actual));
    } else {
        // realpath preserved the alias despite two links in this directory.
        assert_matches!(preview, Err(GcError::Io { path, .. }) if path == fx.file(renamed).path());
    }
}

#[cfg(unix)]
#[test]
fn a_preview_does_not_guess_between_unicode_hard_links() {
    // A volume can fold long s to s but predate the uppercase ram's horn.
    // Rust lowercases the second link to the lookup name of the first.
    let links = vec!["\u{17f}\u{264}.c.o".into(), "s\u{a7cb}.c.o".into()];
    assert!(link_alias(std::ffi::OsStr::new("s\u{264}.c.o"), links).is_err());
    // A volume can normalize the Kelvin sign to K while distinguishing case.
    let links = vec!["\u{212a}.c.o".into(), "k.c.o".into()];
    assert!(link_alias(std::ffi::OsStr::new("K.c.o"), links).is_err());
    let links = vec!["i.c.o".into(), "\u{131}.c.o".into()];
    assert!(link_alias(std::ffi::OsStr::new("I.c.o"), links).is_err());
}

#[cfg(unix)]
#[test]
fn a_preview_counts_each_recorded_hard_link() {
    let fx = Fixture::new();
    let old = "dev/obj/old.c.o";
    let other = "dev/obj/other.cpp.o";
    fx.build(DAY, &[old, other]);
    fs::remove_file(fx.file(other)).unwrap();
    fs::hard_link(fx.file(old), fx.file(other)).unwrap();
    work_days(&fx, DAY, 2, &[APP]);
    let policy = Policy {
        max_size: Some(0),
        ..max_age(30)
    };
    let expected = [old, other];
    assert_eq!(fx.collected(&fx.collect(policy, true)), expected);
    assert_eq!(fx.collected(&fx.collect(policy, false)), expected);
}

#[test]
fn spellings_that_differ_only_in_case_are_sized_once() {
    let fx = Fixture::new();
    let old = "dev/packages/app/obj/app/src/Util.cc.o";
    let new = "dev/packages/app/obj/app/src/util.cc.o";
    fx.build(DAY, &[old, APP]);
    work_days(&fx, DAY, 2, &[new]);
    // Each file holds its own path.
    let fits = (new.len() + APP.len()) as u64;
    let report = fx.collect(
        Policy {
            max_size: Some(fits),
            ..max_age(30)
        },
        false,
    );
    assert!(report.collected.is_empty(), "{:?}", report.collected);
    assert_eq!(report.retained_bytes, Some(fits));
}

#[test]
fn a_missing_spelling_does_not_hide_an_existing_one_from_the_size_budget() {
    let fx = Fixture::new();
    let old = "dev/packages/app/obj/app/src/Util.cc.o";
    let new = "dev/packages/app/obj/app/src/util.cc.o";
    // The old spelling's object is gone (a `cabin clean` of the profile,
    // say) but the catalog still lists it.
    let missing = Utf8PathBuf::from_path_buf(fx.file(old).to_path_buf()).unwrap();
    record_use(&fx.build_dir(), [missing.as_path()], DAY).unwrap();
    fx.build(DAY, &[new]);
    work_days(&fx, DAY, 2, &[APP]);
    let policy = Policy {
        max_size: Some(0),
        ..max_age(30)
    };
    let report = fx.try_collect(policy, false, Some(Duration::ZERO)).unwrap();
    assert_eq!(report.collected.len(), 1, "{:?}", report.collected);
    fx.file(new).assert(predicate::path::missing());
}

#[cfg(windows)]
#[test]
fn a_drive_relative_name_is_not_a_relative_path() {
    assert!(!is_valid_relative("dev/C:src/main.cpp"));
    assert!(!is_valid_relative(r"dev/src\/main.cpp"));
    assert!(is_valid_relative("dev/src/main.cpp"));
}

#[test]
fn collection_is_due_once_per_active_day_until_it_completes() {
    let fx = Fixture::new();
    assert!(!fx.build(DAY, &[APP]));
    assert!(!fx.build(DAY, &[APP]));
    assert!(fx.build(DAY + 1, &[APP]));
    assert!(fx.build(DAY + 1, &[APP]), "due until a collection runs");
    fx.collect(Policy::default(), false);
    assert!(!fx.build(DAY + 1, &[APP]));
}

#[test]
fn a_plan_recorded_on_an_earlier_active_day_is_recorded_again() {
    let fx = Fixture::new();
    fx.build(DAY, &[OLD_OBJ, APP]);
    let day = work_days(&fx, DAY, 2, &[NEW_OBJ]);
    fx.build(day, &[OLD_OBJ, APP]);
    assert!(fx.collect(max_age(1), false).collected.is_empty());
}

#[test]
fn a_plan_recorded_today_with_one_more_product_records_it() {
    let fx = Fixture::new();
    fx.build(DAY, &[APP]);
    fx.build(DAY, &[OLD_OBJ, APP]);
    work_days(&fx, DAY, 2, &[APP]);
    assert_eq!(fx.collected(&fx.collect(max_age(1), false)), [OLD_OBJ]);
}

#[test]
fn a_recording_that_failed_is_retried_by_the_next_command() {
    let fx = Fixture::new();
    fx.build(DAY, &[OLD_OBJ, APP]);
    // A directory where the catalog is staged fails its write, after
    // the catalog was read on the next active day.
    let staging = fx
        .build_dir()
        .join(CATALOG_DIR)
        .join(CATALOG_FILE)
        .with_extension(format!("{}.tmp", std::process::id()));
    std::fs::create_dir(&staging).unwrap();
    let products =
        [OLD_OBJ, APP].map(|rel| Utf8PathBuf::from_path_buf(fx.file(rel).to_path_buf()).unwrap());
    record_use(
        &fx.build_dir(),
        products.iter().map(Utf8PathBuf::as_path),
        DAY + 1,
    )
    .unwrap_err();
    std::fs::remove_dir(&staging).unwrap();

    fx.build(DAY + 1, &[OLD_OBJ, APP]);
    work_days(&fx, DAY + 1, 1, &[NEW_OBJ]);
    assert!(
        fx.collect(max_age(1), false).collected.is_empty(),
        "used on the previous active day"
    );
}

#[test]
fn a_plan_recorded_today_does_not_wait_for_another_recording() {
    let fx = Fixture::new();
    fx.build(DAY, &[OLD_OBJ, APP]);
    let _other = BuildDirLock::exclusive(&fx.build_dir().join(CATALOG_DIR), || {}).unwrap();
    let products =
        [OLD_OBJ, APP].map(|rel| Utf8PathBuf::from_path_buf(fx.file(rel).to_path_buf()).unwrap());
    let build_dir = fx.build_dir();
    let (sender, recorded) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = record_use(&build_dir, products.iter().map(Utf8PathBuf::as_path), DAY);
        sender.send(result.map_err(|err| err.to_string())).unwrap();
    });
    recorded
        .recv_timeout(Duration::from_secs(10))
        .expect("recorded again")
        .unwrap();
}

#[test]
fn a_plan_whose_catalog_another_replaced_records_again() {
    let fx = Fixture::new();
    fx.build(DAY, &[OLD_OBJ]);
    std::fs::write(fx.build_dir().join(CATALOG_DIR).join(CATALOG_FILE), "{").unwrap();
    // Another plan replaces the unreadable catalog, forgetting `old.cc.o`.
    fx.build(DAY, &[APP]);
    fx.build(DAY, &[OLD_OBJ]);
    work_days(&fx, DAY, 2, &[NEW_OBJ]);
    let mut collected = fx.collected(&fx.collect(max_age(1), false));
    collected.sort();
    assert_eq!(collected, [APP, OLD_OBJ]);
}

/// A command reads the catalog, another rewrites it, and the first writes
/// back its own snapshot: without one-at-a-time recording the second's
/// update is lost.
#[test]
fn a_recording_waits_for_another_and_keeps_its_update() {
    let fx = Fixture::new();
    fx.build(DAY, &[OLD_OBJ]);
    let catalog = fx.build_dir().join(CATALOG_DIR);
    let other = BuildDirLock::exclusive(&catalog, || {}).unwrap();

    fx.file(APP).write_str("app").unwrap();
    let app = Utf8PathBuf::from_path_buf(fx.file(APP).to_path_buf()).unwrap();
    let build_dir = fx.build_dir();
    let (sender, recorded) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        sender.send(None).unwrap();
        let result = record_use(&build_dir, [app.as_path()], DAY + 1);
        sender
            .send(Some(result.map_err(|err| err.to_string())))
            .unwrap();
    });
    // Timed from the thread's start, which a loaded machine can delay.
    assert!(recorded.recv().unwrap().is_none());
    assert!(
        recorded.recv_timeout(Duration::from_millis(200)).is_err(),
        "recorded while another command was recording"
    );
    // The other command, from the snapshot it read: `old.cc.o` stamped
    // with the new day, and no `app`.
    store(
        &catalog.join(STATE_FILE),
        &State {
            version: FORMAT_VERSION,
            day: DAY + 1,
            index: 2,
            collected: 1,
            plans: Vec::new(),
        },
    )
    .unwrap();
    store(
        &catalog.join(CATALOG_FILE),
        &Catalog {
            version: FORMAT_VERSION,
            entries: BTreeMap::from([(OLD_OBJ.to_owned(), 2)]),
        },
    )
    .unwrap();
    drop(other);
    recorded.recv().unwrap().unwrap().unwrap();

    // Both were used on the second active day, so neither ages past one
    // more.
    work_days(&fx, DAY + 1, 1, &[NEW_OBJ]);
    assert!(fx.collect(max_age(1), false).collected.is_empty());
    work_days(&fx, DAY + 2, 1, &[NEW_OBJ]);
    let mut collected = fx.collected(&fx.collect(max_age(1), false));
    collected.sort();
    assert_eq!(collected, [APP, OLD_OBJ]);
}

#[test]
fn concurrent_recordings_keep_every_product() {
    let fx = Fixture::new();
    let products: Vec<Utf8PathBuf> = (0..8)
        .map(|n| {
            let rel = format!("dev/packages/app/obj/app/src/{n}.cc.o");
            fx.file(&rel).write_str("o").unwrap();
            Utf8PathBuf::from_path_buf(fx.file(&rel).to_path_buf()).unwrap()
        })
        .collect();
    let build_dir = fx.build_dir();
    let start = std::sync::Barrier::new(products.len());
    std::thread::scope(|scope| {
        for product in &products {
            scope.spawn(|| {
                start.wait();
                record_use(&build_dir, [product.as_path()], DAY).unwrap()
            });
        }
    });
    work_days(&fx, DAY, 2, &[APP]);
    assert_eq!(
        fx.collect(max_age(1), false).collected.len(),
        products.len(),
        "every product is tracked"
    );
}

#[test]
fn a_time_limit_stops_removal_after_the_first_file_and_keeps_the_rest_tracked() {
    let fx = Fixture::new();
    let gone = "dev/packages/gone/libgone.a";
    fx.build(DAY, &[OLD_OBJ, gone]);
    let day = work_days(&fx, DAY, 2, &[APP]);
    let report = fx
        .try_collect(max_age(1), false, Some(Duration::ZERO))
        .unwrap();
    assert!(report.incomplete);
    assert_eq!(fx.collected(&report), [OLD_OBJ], "progress, however short");
    fx.file(gone).assert(predicate::path::exists());
    assert!(fx.build(day, &[APP]), "still due");
    assert_eq!(fx.collected(&fx.collect(max_age(1), false)), [gone]);
}

#[test]
fn dry_run_reports_what_a_collection_removes_and_changes_nothing() {
    let fx = Fixture::new();
    let c_object = "dev/packages/gone/obj/gone/src/Cafe\u{301}.c.o";
    fx.build(DAY, &[OLD_OBJ, "dev/packages/gone/libgone.a", c_object]);
    let day = work_days(&fx, DAY, 2, &[APP]);
    let catalog = fx.build_dir().join(CATALOG_DIR);
    let before = snapshot(&catalog);

    let preview = fx.collect(max_age(1), true);
    assert_eq!(
        fx.collected(&preview),
        [OLD_OBJ, "dev/packages/gone/libgone.a", c_object]
    );
    assert_eq!(snapshot(&catalog), before, "a dry run writes nothing");
    fx.file(OLD_OBJ).assert(predicate::path::exists());
    assert!(fx.build(day, &[APP]), "still due");

    let report = fx.collect(max_age(1), false);
    assert_eq!(fx.collected(&report), fx.collected(&preview));
    assert_eq!(report.collected_bytes(), preview.collected_bytes());
    fx.file(c_object).assert(predicate::path::missing());
}

#[test]
fn collection_removes_emptied_directories() {
    let fx = Fixture::new();
    let gone_obj = "dev/packages/gone/obj/gone/src/a.c.o";
    let gone_lib = "dev/packages/gone/libgone.a";
    fx.build(DAY, &[gone_obj, gone_lib, OLD_OBJ]);
    work_days(&fx, DAY, 2, &[NEW_OBJ]);
    fx.collect(max_age(1), false);
    fx.file("dev/packages/gone")
        .assert(predicate::path::missing());
    fx.file("dev/packages").assert(predicate::path::is_dir());
    // `src/` still holds the new object.
    fx.file("dev/packages/app/obj/app/src")
        .assert(predicate::path::is_dir());
}

#[test]
fn collection_removes_an_output_directory_that_held_a_scoped_packages_outputs() {
    let fx = Fixture::new();
    // `acme/lib`'s output directory lies inside `acme`'s.
    fx.build(
        DAY,
        &[
            "dev/packages/acme/obj/acme/src/a.c.o",
            "dev/packages/acme/lib/obj/lib/src/b.c.o",
            OLD_OBJ,
        ],
    );
    work_days(&fx, DAY, 2, &[NEW_OBJ]);
    fx.collect(max_age(1), false);
    fx.file("dev/packages/acme")
        .assert(predicate::path::missing());
}

#[test]
fn collection_removes_an_output_directory_whichever_spelling_held_it() {
    let fx = Fixture::new();
    // Profile `Bench` became `bench`; on a case-insensitive file system
    // both spellings name one directory.
    fx.build(
        DAY,
        &[
            "Bench/packages/acme/lib/obj/lib/src/b.c.o",
            "bench/packages/acme/obj/acme/src/a.c.o",
            OLD_OBJ,
        ],
    );
    work_days(&fx, DAY, 2, &[NEW_OBJ]);
    fx.collect(max_age(1), false);
    fx.file("bench/packages/acme")
        .assert(predicate::path::missing());
}

#[test]
fn size_budget_evicts_least_recently_used_but_spares_recent_products() {
    let fx = Fixture::new();
    let a = "dev/packages/a/liba.a";
    let b = "dev/packages/b/libb.a";
    let c = "dev/packages/c/libc.a";
    fx.build(DAY, &[a]);
    fx.build(DAY + 1, &[b]);
    fx.build(DAY + 2, &[c]);
    fx.build(DAY + 3, &[c]);
    // Each file holds its own path: 21 bytes.
    let policy = Policy {
        max_size: Some(30),
        ..max_age(30)
    };
    let report = fx.collect(policy, false);
    assert_eq!(fx.collected(&report), [a, b], "oldest first, until it fits");
    assert!(
        report
            .collected
            .iter()
            .all(|c| c.reason == Reason::SizeBudget)
    );
    assert_eq!(report.retained_bytes, Some(21));

    // Products used on the current or previous active day are kept even
    // when they alone exceed the budget.
    fx.build(DAY + 3, &[a, b]);
    fx.build(DAY + 4, &[c]);
    let report = fx.collect(
        Policy {
            max_size: Some(1),
            ..max_age(30)
        },
        false,
    );
    assert!(report.collected.is_empty());
    assert_eq!(report.retained_bytes, Some(63));
    fx.file(a).assert(predicate::path::exists());
}

#[test]
fn a_recent_product_through_a_link_can_still_have_an_old_direct_path() {
    let fx = Fixture::new();
    let live = "dev/live/foo.c.o";
    fx.build(DAY, &["dev/src/foo.c.o", "dev/src/foo.C.o"]);
    if !symlink_dir(&fx.file("dev/src"), &fx.file("dev/live")) {
        return;
    }
    work_days(&fx, DAY, 2, &[live]);
    let budget = Policy {
        max_size: Some(0),
        ..max_age(30)
    };
    for policy in [budget, max_age(1)] {
        for preview in [false, true] {
            let result = fx.try_collect(policy, preview, None);
            fx.file(live).assert(live);
            assert_matches!(result, Err(GcError::Io { .. }));
        }
    }
}

#[test]
fn a_symlinked_parent_cannot_inflate_the_size_budget() {
    let fx = Fixture::new();
    let keep = "dev/obj/small.c.o";
    let linked = "other/obj/large.cpp.o";
    fx.build(DAY, &[keep]);
    fx.build(DAY + 1, &[linked]);
    work_days(&fx, DAY + 1, 2, &[APP]);
    let outside = fx.tmp.child("outside");
    outside
        .child("obj/large.cpp.o")
        .write_str("external")
        .unwrap();
    fs::remove_dir_all(fx.file("other")).unwrap();
    if !symlink_dir(&outside, &fx.file("other")) {
        return;
    }
    let fits = (APP.len() + keep.len()) as u64;
    let policy = Policy {
        max_size: Some(fits),
        ..max_age(30)
    };
    for dry_run in [true, false] {
        let report = fx.collect(policy, dry_run);
        assert!(report.collected.is_empty(), "{:?}", report.collected);
        assert_eq!(report.retained_bytes, Some(fits));
    }
    fx.file(keep).assert(predicate::path::exists());
    outside.child("obj/large.cpp.o").assert("external");
}

#[test]
fn collection_never_follows_or_removes_links_and_directories() {
    let fx = Fixture::new();
    let outside = fx.tmp.child("outside");
    outside
        .child("obj/app/src/old.cc.o")
        .write_str("keep")
        .unwrap();
    fx.build(DAY, &[OLD_OBJ, APP]);
    work_days(&fx, DAY, 2, &["dev/packages/other/libother.a"]);

    // Swap the `obj` directory for a link to an unrelated tree, and
    // the executable for a directory.
    std::fs::remove_dir_all(fx.file("dev/packages/app/obj")).unwrap();
    if !symlink_dir(&outside.child("obj"), &fx.file("dev/packages/app/obj")) {
        return;
    }
    std::fs::remove_file(fx.file(APP)).unwrap();
    fx.file(APP).child("data").write_str("keep").unwrap();

    let live = "dev/packages/app/obj/app/src/new.c.o";
    fx.build(DAY + 2, &[live]);
    let report = fx.collect(max_age(1), false);
    assert!(report.collected.is_empty());
    fx.file(live).assert(live);
    outside
        .child("obj/app/src/old.cc.o")
        .assert(predicate::path::exists());
    fx.file(APP).child("data").assert(predicate::path::exists());
    // Neither path names a product any more, so neither stays tracked:
    // a file later put in the executable's place is not Cabin's.
    std::fs::remove_dir_all(fx.file(APP)).unwrap();
    fx.file(APP).write_str("mine").unwrap();
    assert!(fx.collect(max_age(1), true).collected.is_empty());
}

#[test]
fn a_build_directory_that_is_a_link_is_collected() {
    let fx = Fixture::new();
    let disk = fx.tmp.child("disk");
    disk.create_dir_all().unwrap();
    std::fs::remove_dir(fx.build_dir()).unwrap();
    if !symlink_dir(&disk, &fx.build_dir()) {
        return;
    }
    fx.build(DAY, &[OLD_OBJ]);
    work_days(&fx, DAY, 2, &[APP]);
    assert_eq!(fx.collected(&fx.collect(max_age(1), false)), [OLD_OBJ]);
    disk.child(OLD_OBJ).assert(predicate::path::missing());
    disk.child(APP).assert(predicate::path::exists());
}

#[test]
fn a_link_in_place_of_a_catalog_file_redirects_nothing() {
    for file in [STATE_FILE, CATALOG_FILE] {
        let fx = Fixture::new();
        let outside = fx.tmp.child("outside.json");
        outside.write_str("keep").unwrap();
        let catalog = fx.build_dir().join(CATALOG_DIR);
        std::fs::create_dir_all(&catalog).unwrap();
        if !symlink_file(&outside, &catalog.join(file)) {
            return;
        }
        fx.build(DAY, &[OLD_OBJ]);
        outside.assert("keep");
    }
}

#[cfg(unix)]
fn symlink_dir(target: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).unwrap();
    true
}

#[cfg(windows)]
fn symlink_dir(target: &Path, link: &Path) -> bool {
    // Creating a symlink needs Developer Mode or elevation.
    std::os::windows::fs::symlink_dir(target, link).is_ok()
}

#[cfg(unix)]
fn symlink_file(target: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).unwrap();
    true
}

#[cfg(windows)]
fn symlink_file(target: &Path, link: &Path) -> bool {
    std::os::windows::fs::symlink_file(target, link).is_ok()
}

#[test]
fn a_malformed_catalog_authorizes_nothing() {
    let fx = Fixture::new();
    fx.build(DAY, &[OLD_OBJ]);
    work_days(&fx, DAY, 2, &[APP]);
    let path = fx.build_dir().join(CATALOG_DIR).join(CATALOG_FILE);
    let victim = fx.tmp.child("victim");
    victim.write_str("keep").unwrap();
    for body in [
        format!(r#"{{"version":{FORMAT_VERSION},"entries":{{"../victim":1}}}}"#),
        format!(
            r#"{{"version":{FORMAT_VERSION},"entries":{{{:?}:1}}}}"#,
            victim.path().to_str().unwrap()
        ),
        format!(r#"{{"version":{FORMAT_VERSION},"entries":{{}},"extra":1}}"#),
        "not json".to_owned(),
    ] {
        std::fs::write(&path, &body).unwrap();
        let report = fx.collect(max_age(1), false);
        assert_eq!(report.unreadable, 1, "{body}");
        assert!(report.collected.is_empty(), "{body}");
        victim.assert(predicate::path::exists());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            body,
            "kept for inspection"
        );
    }
    fx.file(OLD_OBJ).assert(predicate::path::exists());
}

#[test]
fn legacy_depfile_claims_cannot_authorize_collection() {
    let fx = Fixture::new();
    let path = "dev/packages/app/obj/app/src/main.c.obj.d";
    fx.file(path).write_str("another tool's file").unwrap();
    let dir = fx.build_dir().join(CATALOG_DIR);
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        dir.join(STATE_FILE),
        r#"{"version":2,"day":20000,"index":10,"collected":0,"plans":[]}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join(CATALOG_FILE),
        format!(r#"{{"version":2,"entries":{{"{path}":1}}}}"#),
    )
    .unwrap();

    assert!(fx.collect(max_age(1), true).collected.is_empty());
    fx.build(DAY + 1, &[NEW_OBJ]);
    work_days(&fx, DAY + 1, 3, &[APP]);
    assert_eq!(fx.collected(&fx.collect(max_age(1), false)), [NEW_OBJ]);
    fx.file(path).assert("another tool's file");
}

/// Also when the newer Cabin stopped after the first of its two files,
/// with or without the state of an older one beside it.
#[test]
fn a_newer_catalog_is_neither_recorded_into_nor_collected() {
    for (file, other, beside) in [
        (STATE_FILE, CATALOG_FILE, "an older one"),
        (STATE_FILE, CATALOG_FILE, "a directory"),
        (CATALOG_FILE, STATE_FILE, "an older one"),
        (CATALOG_FILE, STATE_FILE, "nothing"),
    ] {
        let fx = Fixture::new();
        fx.build(DAY, &[OLD_OBJ]);
        // The second day makes a collection due.
        fx.build(DAY + 1, &[OLD_OBJ]);
        let dir = fx.build_dir().join(CATALOG_DIR);
        if beside != "an older one" {
            std::fs::remove_file(dir.join(other)).unwrap();
        }
        if beside == "a directory" {
            std::fs::create_dir(dir.join(other)).unwrap();
        }
        let newer = format!(r#"{{"version":{},"anything":true}}"#, FORMAT_VERSION + 1);
        std::fs::write(dir.join(file), &newer).unwrap();
        let files = || [STATE_FILE, CATALOG_FILE].map(|f| std::fs::read(dir.join(f)).ok());
        let before = files();
        let product = Utf8PathBuf::from_path_buf(fx.file(APP).to_path_buf()).unwrap();
        assert!(!record_use(&fx.build_dir(), [product.as_path()], DAY + 9).unwrap());
        // The older state remembers today's plan and the collection it lacks.
        let product = Utf8PathBuf::from_path_buf(fx.file(OLD_OBJ).to_path_buf()).unwrap();
        let due = record_use(&fx.build_dir(), [product.as_path()], DAY + 1).unwrap();
        assert_eq!(due, file == CATALOG_FILE && beside == "an older one");
        let err = fx.try_collect(max_age(1), false, None).unwrap_err();
        assert_matches!(
            err,
            GcError::UnsupportedVersion { path, found }
                if path == dir.join(file) && found == FORMAT_VERSION + 1,
            "{file} beside {beside}"
        );
        assert_eq!(files(), before, "{file} beside {beside}");
    }
}

#[test]
fn a_lost_or_corrupt_clock_restarts_without_aging_anything_early() {
    let fx = Fixture::new();
    fx.build(DAY, &[OLD_OBJ]);
    work_days(&fx, DAY, 5, &[APP]);
    let state = fx.build_dir().join(CATALOG_DIR).join(STATE_FILE);
    std::fs::write(&state, "{").unwrap();
    assert!(
        fx.collect(max_age(1), false).collected.is_empty(),
        "no clock, no ages"
    );
    // The clock restarts at 1, so no stamp ages by more than the active
    // days counted since: `app`, stamped 6, now looks newest of all.
    work_days(&fx, DAY + 5, 3, &[NEW_OBJ]);
    let report = fx.collect(max_age(1), false);
    assert_eq!(fx.collected(&report), [OLD_OBJ]);
    fx.file(APP).assert(predicate::path::exists());
}

#[test]
fn an_unsafe_build_directory_is_refused() {
    let fx = Fixture::new();
    let err = collect(&CollectRequest {
        build_dir: &fx.tmp.child("ws"),
        workspace_root: &fx.tmp.child("ws"),
        package_roots: &[],
        protected_source_paths: &[],
        policy: Policy::default(),
        dry_run: true,
        time_limit: None,
    })
    .unwrap_err();
    assert_matches!(
        err,
        GcError::UnsafeBuildDir(CleanError::WorkspaceRootBuildDir(_))
    );
}

#[cfg(target_os = "macos")]
#[test]
fn an_unreachable_alias_does_not_release_a_current_product() {
    let fx = Fixture::new();
    let old = "dev/packages/app/obj/app/src/caf\u{e9}.cpp.o";
    let new = "dev/packages/app/obj/app/src/cafe\u{301}.cpp.o";
    fx.build(DAY, &[old]);
    if !fx.file(new).exists() {
        return;
    }
    work_days(&fx, DAY, 2, &[new]);
    // Only the decomposed spelling reaches Darwin's 1024-byte path limit.
    let mut parent = fx.tmp.canonicalize().unwrap();
    let len = 1023 - 1 - old.len();
    while len - parent.as_os_str().len() > 200 {
        parent.push("d".repeat(100));
    }
    fs::create_dir_all(&parent).unwrap();
    let link = parent.join("x".repeat(len - parent.as_os_str().len() - 1));
    std::os::unix::fs::symlink(fx.build_dir(), &link).unwrap();
    assert!(link.join(old).is_file());
    assert_eq!(
        fs::symlink_metadata(link.join(new)).unwrap_err().kind(),
        io::ErrorKind::InvalidFilename
    );
    let result = collect(&CollectRequest {
        build_dir: &link,
        workspace_root: &fx.tmp.child("ws"),
        package_roots: &[],
        protected_source_paths: &[],
        policy: max_age(1),
        dry_run: false,
        time_limit: None,
    });
    fx.file(new).assert(new);
    assert_matches!(result, Err(GcError::Io { .. }));
}

#[cfg(unix)]
#[test]
fn previewing_links_in_different_directories_needs_no_listing() {
    use std::os::unix::fs::PermissionsExt as _;

    let fx = Fixture::new();
    let old = "dev/obj/old.cpp.o";
    let other = "dev/other/old.c.o";
    fx.build(DAY, &[old, other]);
    fs::remove_file(fx.file(other)).unwrap();
    fs::hard_link(fx.file(old), fx.file(other)).unwrap();
    work_days(&fx, DAY, 2, &[APP]);
    let dir = fx.file("dev/obj");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o300)).unwrap();
    let preview = fx.try_collect(max_age(1), true, None);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(fx.collected(&preview.unwrap()), [old, other]);
}

#[test]
fn a_name_too_long_for_the_volume_does_not_block_collection() {
    let fx = Fixture::new();
    fx.build(DAY, &[OLD_OBJ]);
    // Including a name that crosses 255 UTF-16 code units on Windows.
    for stem in ["x".repeat(252), "\u{1f431}".repeat(126)] {
        let name = format!("dev/packages/app/obj/app/src/{stem}.c.o");
        let missing = Utf8PathBuf::from_path_buf(fx.file(&name).to_path_buf()).unwrap();
        record_use(&fx.build_dir(), [missing.as_path()], DAY).unwrap();
    }
    work_days(&fx, DAY, 2, &[APP]);
    let policy = Policy {
        max_size: Some(0),
        ..max_age(30)
    };
    #[cfg(unix)]
    let dir = fx.file("dev/packages/app/obj/app/src");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        dir.child("keep").touch().unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o300)).unwrap();
    }
    let preview = fx.try_collect(policy, true, None);
    let actual = fx.try_collect(policy, false, None);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(fx.collected(&preview.unwrap()), [OLD_OBJ]);
    assert_eq!(fx.collected(&actual.unwrap()), [OLD_OBJ]);
}

#[cfg(unix)]
#[test]
fn previewing_one_tracked_link_needs_no_directory_listing() {
    use std::os::unix::fs::PermissionsExt as _;

    let fx = Fixture::new();
    let old = "dev/Obj/old.cpp.o";
    fx.build(DAY, &[old]);
    let alias = "dev/obj/old.cpp.o";
    if fx.file(alias).exists() {
        fx.build(DAY, &[alias]);
    }
    fs::hard_link(fx.file(old), fx.tmp.child("untracked")).unwrap();
    work_days(&fx, DAY, 2, &[APP]);
    let dir = fx.file("dev/Obj");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o300)).unwrap();
    let preview = fx.try_collect(max_age(1), true, None);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(fx.collected(&preview.unwrap()), [old]);
}

#[cfg(unix)]
#[test]
fn a_product_that_cannot_be_removed_is_reported_and_stays_tracked() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    fx.build(DAY, &[OLD_OBJ]);
    work_days(&fx, DAY, 2, &[APP]);
    let dir = fx.file("dev/packages/app/obj/app/src");
    let probe = dir.child("untracked");
    probe.touch().unwrap();
    dir.child("keep").touch().unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    // A privileged user may still be able to unlink in this directory.
    let removal = std::fs::remove_file(&probe);
    let report = fx.try_collect(max_age(1), false, None);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let report = report.unwrap();
    if let Err(error) = removal {
        assert_matches!(
            report.failed.as_slice(),
            [(path, cause)] if *path == fx.build_dir().join(OLD_OBJ) && cause.kind() == error.kind()
        );
        assert!(report.collected.is_empty());
        fx.file(OLD_OBJ).assert(predicate::path::exists());
        assert_eq!(fx.collected(&fx.collect(max_age(1), false)), [OLD_OBJ]);
    } else {
        assert!(report.failed.is_empty());
        assert_eq!(fx.collected(&report), [OLD_OBJ]);
    }
    assert!(!fx.file(OLD_OBJ).exists());
}

#[test]
fn plan_products_lists_every_product_and_depfile() {
    use cabin_driver::{
        ArchiveAction, CollateAction, CollateUnit, CompileAction, CompileArguments, CompileMode,
        Dialect, LinkAction, ModuleCompile, ModuleFormat, PchFormat, PrecompiledHeader,
    };
    let compile = |object: &str, mode: CompileMode| {
        // A scan stands for a module source.
        let modules = matches!(mode, CompileMode::Scan { .. }).then(|| {
            Box::new(ModuleCompile {
                format: ModuleFormat::Clang,
                interface: Some(format!("{object}.pcm").into()),
                map: format!("{object}.modmap").into(),
                dyndep: "/b/m.dd".into(),
            })
        });
        let depfile = match &mode {
            CompileMode::Scan { report, .. } => format!("{report}.d"),
            _ => format!("{object}.d"),
        };
        BuildAction::Compile(CompileAction {
            standard: cabin_core::LanguageStandard::C(cabin_core::CStandard::C11),
            gnu_extensions: false,
            source: "/src/a.c".into(),
            object: object.into(),
            mode,
            depfile: Some(depfile.into()),
            clang_depfile: false,
            module_response: None,
            clang_cl: false,
            compiler: "cc".into(),
            target: None,
            sysroot: None,
            compiler_wrapper: None,
            arguments: CompileArguments {
                opt_level: cabin_core::OptLevel::O0,
                debug_info: false,
                define_ndebug: false,
                include_dirs: vec![],
                system_include_dirs: vec![],
                defines: vec![],
                instruction_sets: vec![],
                fp_contract: None,
                float_store: false,
                strict_aliasing: true,
                wrapv: false,
                objc_arc: false,
                pic: false,
                dynamic_runtime: false,
                zc_cplusplus: false,
                enable_cxx_modules: false,
                provider_flags: vec![],
                extra_flags: vec![],
            },
            modules,
            header_units: Vec::new(),
            header_map: None,
            pch: None,
            flag_files: Vec::new(),
            description: String::new(),
        })
    };
    let scan = CompileMode::Scan {
        report: "/b/m.o.ddi".into(),
        scanner: None,
    };
    let BuildAction::Compile(mut interface) = compile("/b/m.o", scan.clone()) else {
        unreachable!()
    };
    interface.mode = CompileMode::Object;
    interface.depfile = Some("/b/m.o.d".into());
    // GCC's artifact is the compile's object; MSVC's is beside it.
    let precompile = |format, object: &str, artifact: &str, stub: &str, source: &str| {
        let pch = PrecompiledHeader {
            format,
            header: "/src/pch.h".into(),
            artifact: artifact.into(),
            stub: Some(stub.into()),
        };
        let BuildAction::Compile(mut action) =
            compile(object, CompileMode::Precompile(Box::new(pch)))
        else {
            unreachable!()
        };
        action.source = source.into();
        BuildAction::Compile(action)
    };
    let graph = BuildGraph {
        actions: vec![
            compile("/b/a.o", CompileMode::Object),
            precompile(
                PchFormat::Gcc,
                "/b/g/pch.h.gch",
                "/b/g/pch.h.gch",
                "/b/g/pch.h",
                "/b/g/pch-source.h",
            ),
            precompile(
                PchFormat::Msvc,
                "/b/v/pch.obj",
                "/b/v/pch.pch",
                "/b/v/pch.cpp",
                "/b/v/pch.cpp",
            ),
            BuildAction::Compile(interface),
            compile("/b/m.o", scan),
            BuildAction::Collate(CollateAction {
                target: String::new(),
                format: ModuleFormat::Clang,
                standard: String::new(),
                units: vec![CollateUnit {
                    source: "/src/m.cppm".into(),
                    scan: "/b/m.o.ddi".into(),
                    output: "/b/m.o".into(),
                    map: "/b/m.o.modmap".into(),
                    interface: Some("/b/m.o.pcm".into()),
                    headers: Vec::new(),
                }],
                dependencies: vec![],
                dyndep: "/b/m.dd".into(),
                table: "/b/m.json".into(),
                description: String::new(),
            }),
            compile(
                "/b/c.o",
                CompileMode::SyntaxOnly {
                    stamp: "/b/c.o.check".into(),
                },
            ),
            BuildAction::Archive(ArchiveAction {
                archiver: "ar".into(),
                windows_rsp_quoting: false,
                output: "/b/liba.a".into(),
                inputs: vec!["/b/a.o".into()],
                description: String::new(),
            }),
            BuildAction::Link(LinkAction {
                linker: "cc".into(),
                clang_cl: false,
                target: None,
                sysroot: None,
                output: "/b/app".into(),
                produces: cabin_driver::LinkOutput::Executable,
                rpath: Vec::new(),
                rpath_link: Vec::new(),
                inputs: vec!["/b/liba.a".into()],
                arguments: vec![],
                link_libs: vec![],
                frameworks: vec![],
                weak_frameworks: vec![],
                rerun_stamp: None,
                flag_files: Vec::new(),
                description: String::new(),
            }),
        ],
        dialect: Dialect::GnuLike,
        default_outputs: vec![],
        target_outputs: std::collections::BTreeMap::new(),
        shared_libraries: std::collections::BTreeMap::new(),
        exports: std::collections::BTreeMap::new(),
        plugins: std::collections::BTreeMap::new(),
        planned_packages: BTreeSet::new(),
        build_context_packages: BTreeSet::new(),
        compile_commands: vec![],
        standard_violations: vec![],
        standard_compat_violations: vec![],
        pch_notes: Vec::new(),
        flag_stamps: std::collections::BTreeMap::new(),
    };
    let products: Vec<&str> = plan_products(&graph, |dialect, action| {
        action.products_for(dialect, false)
    })
    .map(Utf8Path::as_str)
    .collect();
    assert_eq!(
        products,
        [
            "/b/a.o",
            "/b/a.o.d",
            "/b/g/pch.h.gch",
            "/b/g/pch.h.gch.d",
            "/b/g/pch.h",
            "/b/g/pch-source.h",
            "/b/v/pch.obj",
            "/b/v/pch.pch",
            "/b/v/pch.obj.d",
            "/b/v/pch.cpp",
            "/b/m.o",
            "/b/m.o.d",
            "/b/m.o.pcm",
            "/b/m.o.ddi",
            "/b/m.o.ddi.d",
            "/b/m.dd",
            "/b/m.json",
            "/b/m.o.modmap",
            "/b/c.o.check",
            "/b/c.o.d",
            "/b/liba.a",
            "/b/app"
        ]
    );
}

#[test]
fn only_one_process_holds_the_lock_exclusively() {
    let fx = Fixture::new();
    let mut waited = false;
    let first = BuildDirLock::shared(&fx.build_dir(), || waited = true).unwrap();
    let second = BuildDirLock::shared(&fx.build_dir(), || waited = true).unwrap();
    assert!(!waited, "shared holders do not wait for each other");
    let probe = std::fs::File::options()
        .read(true)
        .write(true)
        .open(fx.build_dir().join(LOCK_FILENAME))
        .unwrap();
    let exclusive = first
        .try_exclusive(|| panic!("another reader still holds the lock"))
        .unwrap();
    assert!(exclusive.is_none());
    drop(second);
    assert_matches!(probe.try_lock(), Err(std::fs::TryLockError::WouldBlock));

    let result = first
        .try_exclusive(|| {
            assert_matches!(
                probe.try_lock_shared(),
                Err(std::fs::TryLockError::WouldBlock)
            );
            7
        })
        .unwrap();
    assert_eq!(result, Some(7));
    // A second reader alone cannot distinguish a shared lock from no lock.
    assert_matches!(probe.try_lock(), Err(std::fs::TryLockError::WouldBlock));
    probe.try_lock_shared().unwrap();
    probe.unlock().unwrap();
    drop(first);
    probe.try_lock().unwrap();
}

#[cfg(unix)]
#[test]
fn a_link_at_the_lock_path_is_not_followed() {
    let fx = Fixture::new();
    let target = fx.tmp.path().join("target");
    std::fs::create_dir_all(fx.build_dir()).unwrap();
    std::os::unix::fs::symlink(&target, fx.build_dir().join(LOCK_FILENAME)).unwrap();
    BuildDirLock::exclusive(&fx.build_dir(), || {}).unwrap_err();
    assert!(!target.exists());
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    out
}
