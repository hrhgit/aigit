use super::*;

#[test]
fn candidates_interleave_two_classes_without_starvation() {
    let disk = DiskDb::new("candidates");
    let (a, b) = disk.pair();

    // Round 1: settle b1, p2, done to checked=1; leave p1 at checked=0.
    let t1 = a.publish_target(None, "m1", "main").unwrap().unwrap();
    assert!(
        a.inventory(
            &t1,
            &[
                dir("b1", b"/wt/b1", false),
                dir("p1", b"/wt/p1", false),
                dir("p2", b"/wt/p2", false),
                dir("done", b"/wt/done", false),
            ],
        )
        .unwrap()
    );
    let t1_inv = a.follow_target().unwrap().unwrap();
    let r1 = a.candidates(&t1_inv, 8).unwrap();
    for id in ["b1", "p2", "done"] {
        assert!(
            a.settle(&t1_inv, &ticket_by_id(&r1, id), None, None)
                .unwrap()
        );
    }

    // Round 2: add b0a/b0b (checked=0), settle done & p2 (checked=2), poke p0/p1/p2.
    let t2 = b
        .publish_target(Some(&t1_inv), "m2", "main")
        .unwrap()
        .unwrap();
    assert!(
        b.inventory(
            &t2,
            &[
                dir("b0a", b"/wt/b0a", false),
                dir("b0b", b"/wt/b0b", false),
                dir("b1", b"/wt/b1", false),
                dir("p1", b"/wt/p1", false),
                dir("p2", b"/wt/p2", false),
                dir("done", b"/wt/done", false),
            ],
        )
        .unwrap()
    );
    let t2_inv = a.follow_target().unwrap().unwrap();
    let r2 = a.candidates(&t2_inv, 10).unwrap();
    for id in ["done", "p2"] {
        assert!(
            a.settle(&t2_inv, &ticket_by_id(&r2, id), None, None)
                .unwrap()
        );
    }
    b.poke_follow_dir("p0", b"/wt/p0").unwrap();
    b.poke_follow_dir("p1", b"/wt/p1").unwrap();
    b.poke_follow_dir("p2", b"/wt/p2").unwrap();

    // Poked class: [p0(0), p1(0), p2(2)]; Behind class: [b0a(0), b0b(0), b1(1)]; done excluded.
    assert!(a.candidates(&t2_inv, 0).unwrap().is_empty());
    let ids = |n| -> Vec<String> {
        b.candidates(&t2_inv, n)
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect()
    };
    assert_eq!(ids(3), vec!["p0", "b0a", "p1"]);
    assert_eq!(ids(4), vec!["p0", "b0a", "p1", "b0b"]);
    assert_eq!(ids(10), vec!["p0", "b0a", "p1", "b0b", "p2", "b1"]);

    // Asymmetric drain: 3 poked vs 1 behind fills batch with remaining poked rows.
    let full = a.candidates(&t2_inv, 10).unwrap();
    for id in ["b0a", "b0b"] {
        assert!(
            a.settle(&t2_inv, &ticket_by_id(&full, id), None, None)
                .unwrap()
        );
    }
    assert_eq!(ids(4), vec!["p0", "b1", "p1", "p2"]);

    // Asymmetric drain: 1 poked vs 3 behind fills batch with remaining behind rows.
    for id in ["p0", "p1"] {
        assert!(
            a.settle(&t2_inv, &ticket_by_id(&full, id), None, None)
                .unwrap()
        );
    }
    assert!(
        a.inventory(
            &t2_inv,
            &[
                dir("b0a", b"/wt/b0a-new", false),
                dir("b0b", b"/wt/b0b-new", false),
            ],
        )
        .unwrap()
    );
    assert_eq!(ids(4), vec!["p2", "b0a", "b0b", "b1"]);
}

#[test]
fn raw_path_bytes_round_trip_and_match_exactly() {
    let disk = DiskDb::new("raw-paths");
    let (a, b) = disk.pair();

    let raw_p0 = b"/wt/\x80\xff/p0\x00git";
    let raw_b0 = b"/wt/\xfe\x81/b0\x00git";
    let raw_dep = b"d/lock/\xff\xfe\x00/index.lock";

    let t1 = a.publish_target(None, "m1", "main").unwrap().unwrap();
    assert!(a.inventory(&t1, &[dir("b0", raw_b0, false)]).unwrap());
    let t1_inv = b.follow_target().unwrap().unwrap();
    b.poke_follow_dir("p0", raw_p0).unwrap();

    // Non-UTF-8 and NUL-containing gitdir BLOBs survive both inventory and poke across connections.
    let rows = a.candidates(&t1_inv, 8).unwrap();
    let tk_p0 = ticket_by_id(&rows, "p0");
    let tk_b0 = ticket_by_id(&rows, "b0");
    assert_eq!(tk_p0.gitdir, raw_p0);
    assert_eq!(tk_b0.gitdir, raw_b0);
    assert!(b.current(&t1_inv, &tk_p0).unwrap());

    // Mutating a single non-UTF-8 byte rejects current/settle.
    let mut wrong = tk_p0.clone();
    wrong.gitdir[4] ^= 0x01;
    assert!(!b.current(&t1_inv, &wrong).unwrap());
    assert!(!b.settle(&t1_inv, &wrong, None, None).unwrap());

    // Raw non-UTF-8 dependency round-trips intact through settle + waits.
    assert!(
        b.settle(&t1_inv, &tk_p0, Some("busy"), Some(raw_dep))
            .unwrap()
    );
    let waits = a.waits().unwrap();
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].1, raw_dep);

    // Changing one raw byte in inventory triggers gitdir<>excluded.gitdir and resets checked=0.
    let mut raw_p0_alt = raw_p0.to_vec();
    raw_p0_alt[5] ^= 0x01;
    assert!(
        a.inventory(&t1_inv, &[dir("p0", &raw_p0_alt, false)])
            .unwrap()
    );
    let moved = ticket_by_id(&b.candidates(&t1_inv, 8).unwrap(), "p0");
    assert_eq!(moved.gitdir, raw_p0_alt);
    assert_eq!(moved.checked, 0);
    assert!(a.waits().unwrap().is_empty());
}

#[test]
fn pages_do_not_wait_for_earlier_rows_and_missing_directory_table_resets_epoch() {
    let disk = DiskDb::new("pages");
    let (a, b) = disk.pair();
    let target = a.publish_target(None, "m", "main").unwrap().unwrap();
    let dirs: Vec<_> = (0..69)
        .map(|i| dir(&format!("dir-{i:02}"), b"path", false))
        .collect();
    a.inventory(&target, &dirs).unwrap();
    for (id, path, _) in dirs.iter().step_by(3) {
        b.poke_follow_dir(id, path).unwrap();
    }
    let mut cursor = Cursor::default();
    let mut seen = std::collections::HashSet::new();
    for size in [32, 32, 5, 0] {
        let rows = a.next_page(&target, 32, &mut cursor).unwrap();
        assert_eq!(rows.len(), size);
        for t in rows {
            assert!(seen.insert(t.id));
        }
    }
    let old = a.candidates(&target, 1).unwrap().pop().unwrap();
    disk.raw_conn()
        .execute_batch("DROP TABLE follow_dir")
        .unwrap();
    assert_eq!(b.follow_target().unwrap(), None);
    let rebuilt = b.publish_target(None, "m", "main").unwrap().unwrap();
    assert_ne!(rebuilt.epoch, target.epoch);
    assert!(b.inventory(&rebuilt, &dirs).unwrap());
    assert!(!a.settle(&target, &old, None, None).unwrap());
    assert_eq!(a.candidates(&rebuilt, 100).unwrap().len(), dirs.len());
}

#[test]
fn inventory_prunes_only_unpoked_gone_rows_and_tracks_connected_and_issues() {
    let disk = DiskDb::new("prune-connected-issues");
    let (a, b) = disk.pair();
    let t1 = a.publish_target(None, "m1", "main").unwrap().unwrap();
    let live = [
        dir("d-live", b"/wt/live", false),
        dir("d-gone", b"/wt/gone", false),
        dir("d-poked", b"/wt/poked", false),
    ];
    assert!(a.inventory_with(&t1, &live, &[], true).unwrap());
    let t1_inv = b.follow_target().unwrap().unwrap();
    assert!(t1_inv.inventory_issues);
    for tk in a.candidates(&t1_inv, 10).unwrap() {
        let reason = (tk.id == "d-live").then_some("held");
        assert!(a.settle(&t1_inv, &tk, reason, None).unwrap());
    }
    assert_eq!(a.deferred_dirs(&t1_inv).unwrap().len(), 1);
    assert!(!a.due(&t1_inv).unwrap());
    a.record_connected("d-at-main", b"/wt/at-main", "m1")
        .unwrap();
    assert!(!a.due(&t1_inv).unwrap());
    a.record_connected("d-behind", b"/wt/behind", "m0").unwrap();
    assert!(a.due(&t1_inv).unwrap());
    b.poke_follow_dir("d-poked", b"/wt/poked").unwrap();
    let prune = vec![
        ("d-gone".into(), b"/wt/gone".to_vec()),
        ("d-poked".into(), b"/wt/poked".to_vec()),
        ("d-live".into(), b"/wt/wrong-path".to_vec()),
    ];
    assert!(
        a.inventory_with(&t1_inv, &[dir("d-live", b"/wt/live", false)], &prune, false)
            .unwrap()
    );
    let ids: Vec<_> = a
        .all_follow_dirs()
        .unwrap()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert!(!ids.contains(&"d-gone".to_string()));
    assert!(ids.contains(&"d-live".to_string()));
    assert!(ids.contains(&"d-at-main".to_string()));
    assert!(
        a.candidates(&t1_inv, 10)
            .unwrap()
            .iter()
            .any(|t| t.id == "d-poked")
    );
    assert!(!b.follow_target().unwrap().unwrap().inventory_issues);
}
