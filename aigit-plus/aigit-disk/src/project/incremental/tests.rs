use super::*;
use aigit_fs::history::Changes;
use aigit_test_kit::TestRepo;

fn run(dir: &Path, before: Rows, changes: Changes) -> Walk {
    let mut walk = Walk {
        before,
        ..Walk::default()
    };
    walk.observations.by_root.insert(dir.to_owned(), changes);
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
    walk.observations
        .by_root
        .insert(dir.clone(), Changes::default());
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

#[test]
fn verified_sweep_corrects_missed_writes_and_never_takes_a_stale_prefetch() {
    let lab = TestRepo::scratch("aigit-disk", "usage-missed");
    let repo = &lab.repo;
    let dir = repo.join("shared-parent/leaf");
    let state = repo.join("disk");
    fs::create_dir_all(&dir).unwrap();
    let f = dir.join("artifact");
    fs::write(&f, [7; 96]).unwrap();
    let mut old = run(&dir, Rows::new(), Changes::default()).after;
    let dev = old[&dir].id.0;
    let mut reader = DiskReader::default();
    for (bytes, late, expect_correction) in [
        (16384, false, 1),
        (16384, false, 0),
        (96, false, 1),
        (65536, true, 0),
    ] {
        let mut walk = Walk {
            before: old,
            ..Walk::default()
        };
        let mut events = Changes::default();
        if !late {
            fs::write(&f, vec![3; bytes]).unwrap();
        }
        walk.prefetch(repo, dev, &state);
        assert_eq!(walk.prefetched.len(), 1);
        if late {
            fs::write(&f, vec![5; bytes]).unwrap();
            events.dirs.insert(dir.clone());
        }
        walk.observations.by_root.insert(repo.clone(), events);
        let actual = walk.verified_layer(&mut reader, &dir, &state).unwrap();
        let expected = platform::file_disk_info(&fs::metadata(&f).unwrap()).disk_bytes;
        assert_eq!(actual.files.unique, expected);
        assert_eq!(walk.after[&dir].unique, expected);
        assert_eq!(walk.corrected, expect_correction);
        assert_eq!(walk.early, usize::from(!late));
        old = walk.after;
    }
    // The parent wasn't in the old table. Even if the leaf itself is
    // identical, prefetch must never reach it through the new symlink.
    let moved = lab.root.join("moved");
    fs::rename(repo.join("shared-parent"), &moved).unwrap();
    std::os::unix::fs::symlink(moved, repo.join("shared-parent")).unwrap();
    let mut walk = Walk {
        before: old,
        ..Walk::default()
    };
    walk.prefetch(repo, dev, &state);
    assert!(walk.prefetched.is_empty());
}
