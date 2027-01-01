use super::*;
use aigit_test_kit::TestRepo;

fn run(dir: &Path, before: Rows, changes: Changes) -> Walk {
    let mut walk = Walk {
        before,
        ..Walk::default()
    };
    walk.changes.insert(dir.to_owned(), changes);
    let mut reader = DiskReader::default();
    walk.layer(&mut reader, dir, &dir.join("disk")).unwrap();
    walk
}

#[test]
fn in_place_growth_needs_a_notification_or_a_rescan() {
    let lab = TestRepo::scratch("aigit-disk", "same-mtime");
    let dir = &lab.repo;
    fs::create_dir_all(dir).unwrap();
    let f = dir.join("artifact");
    fs::write(&f, b"x").unwrap();
    let old = run(dir, Rows::new(), Changes::gap("cold"));
    let previous = old.after[dir].unique;
    let clean = run(dir, old.after, Changes::default());
    assert_eq!((clean.read, clean.reused, clean.files_saved), (0, 1, 1));
    fs::write(&f, vec![2; 65536]).unwrap();
    let stale = run(dir, clean.after, Changes::default());
    let mut changed = Changes::default();
    changed.dirs.insert(dir.clone());
    let fresh = run(dir, stale.after, changed);
    assert_eq!((stale.reused, fresh.read), (1, 1));
    assert!(fresh.after[dir].unique > previous);
    let check = run(dir, fresh.after, Changes::gap("stream_gap"));
    assert_eq!(check.read, 1);
}

#[test]
fn recheck_shared_files_and_never_restore_a_symlink_as_a_child_dir() {
    let lab = TestRepo::scratch("aigit-disk", "compare-links");
    let dir = &lab.repo;
    let sub = dir.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(dir.join("f"), b"first").unwrap();
    let old = run(dir, Rows::new(), Changes::default());
    let row = &old.after[dir];
    assert!(row.restore(dir).is_some());
    fs::remove_dir(&sub).unwrap();
    std::os::unix::fs::symlink(&lab.root, &sub).unwrap();
    assert!(row.restore(dir).is_none());
    let alias = lab.root.join("other");
    fs::hard_link(dir.join("f"), &alias).unwrap();
    let shared = run(dir, old.after, Changes::gap("hardlink"));
    assert_eq!(shared.shared, 1);
    assert!(shared.after.is_empty());
    fs::write(&alias, vec![4; 65536]).unwrap();
    let updated = run(dir, shared.after, Changes::default());
    assert_eq!((updated.shared, updated.read, updated.reused), (1, 1, 0));
    fs::remove_file(alias).unwrap();
    let unique = run(dir, updated.after, Changes::default());
    assert!(unique.after[dir].unique >= 65536);
}

#[test]
fn replacement_and_state_are_not_reusable_even_without_events() {
    let lab = TestRepo::scratch("aigit-disk", "compare-replaced");
    let dir = &lab.repo;
    fs::create_dir_all(dir).unwrap();
    let old = run(dir, Rows::new(), Changes::default());
    fs::rename(dir, lab.root.join("gone")).unwrap();
    fs::create_dir(dir).unwrap();
    let now = run(dir, old.after, Changes::default());
    assert_eq!(now.read, 1);
    let mut walk = Walk {
        before: now.after,
        ..Walk::default()
    };
    walk.changes.insert(dir.clone(), Changes::default());
    walk.layer(&mut DiskReader::default(), dir, dir).unwrap();
    assert_eq!(walk.read, 1);
    assert!(walk.after.is_empty());
}

#[test]
fn alias_in_another_root_checks_the_volume_and_both_ends_of_the_range() {
    let row = Row {
        id: (7, 1),
        modified: SystemTime::UNIX_EPOCH,
        unique: 4096,
        entries: 2,
        file_ids: Some((20, 40)),
        children: vec![],
    };
    for id in [20, 30, 40] {
        assert!(row.affected(&BTreeSet::from([(7, id)])));
    }
    assert!(!row.affected(&BTreeSet::from([(6, 20), (7, 19), (7, 41), (8, 40)])));
    let malformed = Row {
        file_ids: Some((5, 2)),
        ..row
    };
    assert!(malformed.affected(&BTreeSet::new()));
}
