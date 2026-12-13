//! Recovery across a later landing, including interruption before the first write
//! and a worktree with one of two paths already written.
mod common;
use common::Lab;
use serde_json::json;

#[test]
fn interrupted_sync_and_spread_keep_later_landings() {
    for (auto, point, partial, later) in [
        (false, "merge_before_files", false, "peer again"),
        (false, "merge_before_files", true, "peer again"),
        (false, "merge_files", false, "peer again"),
        (true, "merge_files", false, "peer again"),
        (true, "merge_before_files", true, "landed"),
    ] {
        let lab = Lab::new("revert-recover-files");
        let author = lab.connect("author");
        let peer = lab.connect("peer");
        lab.no_follow();
        lab.set_line(&author, "f.txt", 2, "landed");
        lab.write(&author, "new.txt", "landed\n");
        lab.quiet(&author, &["land"]);
        let landing = lab.main();
        lab.quiet(&peer, &["revert", &landing]);
        let repo = lab.repo();
        // Isolate the automatic path to this directory.
        lab.quiet(&peer, &["hold", "observer"]);
        let failed = if auto {
            lab.git(&repo, &["config", "aigit.follow", "true"]);
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", point)],
                None,
            )
        } else {
            lab.run(
                &author,
                &["sync"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", point)],
                None,
            )
        };
        assert_eq!(failed.code, 86, "{} {}", failed.out, failed.err);
        lab.no_follow();
        if partial {
            std::fs::remove_file(author.join("new.txt")).unwrap();
        }
        lab.quiet(&peer, &["sync"]);
        lab.set_line(&peer, "f.txt", 2, later);
        lab.quiet(&peer, &["land"]);
        lab.write(&author, "mine.txt", "mine\n");
        lab.quiet(&author, &["sync"]);
        lab.quiet(&author, &["land"]);
        assert_eq!(lab.line(&author, "f.txt", 2), later);
        assert_eq!(lab.on_main("f.txt").lines().nth(1), Some(later));
        assert_eq!(lab.on_main("mine.txt"), "mine");
        assert!(!author.join("new.txt").exists());
    }
}

#[test]
fn unregistered_main_recovers_partial_revert_before_next_landing() {
    for (partial, later) in [(false, "landed"), (true, "other peer content")] {
        let lab = Lab::new("revert-main-files");
        let repo = lab.repo();
        let peer = lab.connect("peer");
        lab.set_line(&peer, "f.txt", 2, "landed");
        lab.write(&peer, "new.txt", "landed\n");
        lab.quiet(&peer, &["land"]);
        lab.quiet(&repo, &["queue", "run"]);
        let landing = lab.main();
        lab.no_follow();
        lab.quiet(&peer, &["revert", &landing]);
        lab.git(&repo, &["config", "aigit.follow", "true"]);
        let killed = lab.run(
            &repo,
            &["status"],
            &[
                ("AIGIT_NO_RUNNER", "1"),
                ("AIGIT_FAILPOINT", "main_checkout_before_files"),
            ],
            None,
        );
        assert_eq!(killed.code, 86, "{} {}", killed.out, killed.err);
        if partial {
            std::fs::remove_file(repo.join("new.txt")).unwrap();
        }
        // Advance through the raw boundary, before another CLI command recovers the checkout.
        let main = lab.main();
        let tree = lab.git(&repo, &["rev-parse", &format!("{landing}^{{tree}}")]);
        let next = lab.git(
            &repo,
            &[
                "commit-tree",
                &tree,
                "-p",
                &main,
                "-m",
                "peer restored files",
            ],
        );
        assert_eq!(lab.request(json!({"op":"advance","commit":next})).code, 0);
        let st_pending = lab.quiet(&repo, &["status"]);
        assert_eq!(st_pending["unfinished_write"], true, "{st_pending}");
        let recovered = lab.quiet(&peer, &["sync"]);
        assert_eq!(lab.branch_main(), next, "{recovered}");
        assert_eq!(lab.status(&repo), "");
        lab.quiet(&peer, &["sync"]);
        lab.write(&peer, "extra.txt", "mine\n");
        lab.set_line(&peer, "f.txt", 2, later);
        lab.quiet(&peer, &["land"]);
        lab.quiet(&repo, &["status"]);
        assert_eq!(lab.line(&repo, "f.txt", 2), later);
    }
}

#[test]
fn release_then_publish_takes_in_the_missed_landing_before_later_changes() {
    for new_change in [false, true] {
        let lab = Lab::new("autoland-held");
        let w = lab.connect("author");
        let peer = lab.connect("peer");
        lab.quiet(&w, &["hold", "turn"]);
        lab.set_line(&w, "f.txt", 2, "landed");
        let p = lab.quiet(&w, &["publish"]);
        let req = lab.request(
            json!({"op":"enqueue","change":p["status"]["change"]["id"],"version":p["published"]}),
        );
        assert_eq!(req.code, 0);
        lab.quiet(&peer, &["queue", "run"]);
        let landing = lab.main();
        lab.quiet(&peer, &["revert", &landing]);
        if new_change {
            lab.quiet(&w, &["new", "next"]);
        }
        lab.write(&w, "g.txt", "fresh\n");
        lab.quiet(&w, &["hold", "turn", "--release"]);
        let p = lab.quiet(&w, &["publish", "--catch-up"]);
        assert_eq!(p["base"], lab.main());
        assert_eq!(lab.line(&w, "f.txt", 2), "2");
        lab.quiet(&w, &["land"]);
        assert_eq!(lab.main_line("f.txt", 2), "2");
        assert_eq!(lab.on_main("g.txt"), "fresh");
    }
}

/// V01: Recovery treats disk content as uncommitted edits on `files.from` and
/// three-way merges toward `files.to` — keeping both peer's main edit and user's
/// disjoint edit, and writing conflict markers on conflicting edits.
#[test]
fn v01_recover_third_value_merges_disjoint_and_marks_conflicts() {
    // Part A: clean merge crash + disjoint user edit -> neither edit is lost.
    let lab = Lab::new("v01-disjoint");
    let w = lab.connect("author");
    let peer = lab.connect("peer");
    lab.no_follow();
    lab.set_line(&peer, "f.txt", 2, "peer-line2");
    lab.quiet(&peer, &["land"]);
    let p1 = lab.main();
    let crash = lab.run(
        &w,
        &["sync"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "merge_before_files"),
        ],
        None,
    );
    assert_eq!(crash.code, 86);
    lab.set_line(&w, "f.txt", 8, "user-line8");
    assert_eq!(lab.quiet(&w, &["status"])["unfinished_write"], true);
    lab.quiet(&w, &["sync"]);
    assert_eq!(lab.git(&w, &["rev-parse", "HEAD"]), p1);
    assert_eq!(lab.line(&w, "f.txt", 2), "peer-line2");
    assert_eq!(lab.line(&w, "f.txt", 8), "user-line8");
    lab.quiet(&w, &["land"]);
    assert_eq!(lab.main_line("f.txt", 2), "peer-line2");
    assert_eq!(lab.main_line("f.txt", 8), "user-line8");

    // Part B: conflict merge crash before files + conflicting edit -> rollback keeps user edit,
    // `sync` reports pending conflict cleanly, and `merge` writes conflict markers.
    let lab2 = Lab::new("v01-conflict");
    let w2 = lab2.connect("author");
    let peer2 = lab2.connect("peer");
    lab2.no_follow();
    lab2.set_line(&peer2, "f.txt", 2, "peer-conflict");
    lab2.quiet(&peer2, &["land"]);
    lab2.set_line(&w2, "f.txt", 2, "w-conflict-v1");
    let crash2 = lab2.run(
        &w2,
        &["merge"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "merge_before_files"),
        ],
        None,
    );
    assert_eq!(crash2.code, 86);
    lab2.set_line(&w2, "f.txt", 2, "w-conflict-v2");
    assert_eq!(lab2.quiet(&w2, &["status"])["unfinished_write"], true);
    let rec = lab2.run(&w2, &["sync"], &[], None);
    assert_eq!(rec.code, 1, "{}", rec.out);
    assert_eq!(rec.json["pending"], json!(["f.txt"]), "{}", rec.out);
    assert_eq!(lab2.line(&w2, "f.txt", 2), "w-conflict-v2");
    lab2.quiet(&w2, &["merge"]);
    let st = lab2.quiet(&w2, &["status"]);
    assert_eq!(st["unresolved"], json!(["f.txt"]), "{st}");
    let disk = lab2.read(&w2, "f.txt");
    assert!(
        disk.contains("<<<<<<<")
            && disk.contains("w-conflict-v2")
            && disk.contains("peer-conflict"),
        "{disk}"
    );
    assert_eq!(lab2.run(&w2, &["sync"], &[], None).code, 1);
}

/// V02: Directory-to-file (`d/{a.txt,b.txt} -> d`) partial write recovery
/// restores file `d` instead of leaving `D d`.
#[test]
fn v02_recover_dir_to_file_partial_write_restores_file() {
    for empty_dir in [false, true] {
        let lab = Lab::new("v02-dir-to-file");
        let repo = lab.repo();
        lab.write(&repo, "d/a.txt", "a\n");
        lab.write(&repo, "d/b.txt", "b\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-qm", "add dir d"]);
        lab.quiet(&repo, &["status"]);
        let w = lab.connect("author");
        let peer = lab.connect("peer");
        lab.no_follow();
        std::fs::remove_dir_all(peer.join("d")).unwrap();
        lab.write(&peer, "d", "file-d\n");
        lab.quiet(&peer, &["land"]);
        let crash = lab.run(
            &w,
            &["sync"],
            &[
                ("AIGIT_NO_RUNNER", "1"),
                ("AIGIT_FAILPOINT", "merge_before_files"),
            ],
            None,
        );
        assert_eq!(crash.code, 86);
        std::fs::remove_file(w.join("d/a.txt")).unwrap();
        if empty_dir {
            std::fs::remove_file(w.join("d/b.txt")).unwrap();
        }
        lab.quiet(&w, &["sync"]);
        assert!(w.join("d").is_file(), "d must be restored as a file");
        assert_eq!(lab.read(&w, "d"), "file-d\n");
        assert_eq!(lab.status(&w), "");
        assert!(lab.quiet(&w, &["publish"])["published"].is_null());
    }
}

/// V03: Once HEAD has reached `to`, recovery only removes the journal and
/// never rewrites later edits or unstages index entries.
#[test]
fn v03_recover_after_head_reached_to_preserves_later_edits_and_index() {
    let lab = Lab::new("v03-post-head");
    let repo = lab.repo();
    let w = lab.connect("author");
    let peer = lab.connect("peer");
    lab.no_follow();
    lab.set_line(&peer, "f.txt", 2, "from-main");
    lab.quiet(&peer, &["land"]);
    let p1 = lab.main();
    // Branch worktree crash at `merge_head` (after HEAD moved to p1).
    let crash = lab.run(
        &w,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_head")],
        None,
    );
    assert_eq!(crash.code, 86);
    assert_eq!(lab.git(&w, &["rev-parse", "HEAD"]), p1);
    lab.set_line(&w, "f.txt", 2, "2");
    lab.quiet(&w, &["sync"]);
    assert_eq!(lab.line(&w, "f.txt", 2), "2");

    // Main checkout crash at `close_forget` -> staged edit must stay staged.
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    lab.set_line(&repo, "f.txt", 5, "from-repo");
    let pub_r = lab.quiet(&repo, &["publish"]);
    assert_eq!(
        lab.request(json!({"op":"enqueue","change":pub_r["status"]["change"]["id"],"version":pub_r["published"]})).code,
        0
    );
    let _ = lab.run(
        &repo,
        &["queue", "run"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "close_forget"),
        ],
        None,
    );
    lab.set_line(&repo, "f.txt", 2, "user-staged");
    lab.git(&repo, &["add", "f.txt"]);
    lab.quiet(&repo, &["sync"]);
    let cached = lab.git(&repo, &["show", ":f.txt"]);
    assert_eq!(cached.lines().nth(1), Some("user-staged"), "{cached}");
}

/// V17, V23, V24: manual `sync` recovery closes attached change, `publish` refuses
/// half-written worktree while blocked journal persists, and `abandon` uses `WriteStep`.
#[test]
fn v17_v23_v24_sync_recovery_blocked_publish_and_abandon_write_step() {
    // V17: manual sync crashed at merge_head closes attached change cleanly.
    let lab = Lab::new("v17-v23-v24");
    let repo = lab.repo();
    let w = lab.connect("author");
    let peer = lab.connect("peer");
    lab.no_follow();
    lab.set_line(&w, "f.txt", 2, "mine");
    lab.quiet(&w, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let crash = lab.run(
        &w,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_head")],
        None,
    );
    assert_eq!(crash.code, 86);
    lab.quiet(&w, &["sync"]);
    let open = lab
        .request(json!({"op":"changes","open":true,"with":["dir"]}))
        .json;
    assert_eq!(open["changes"], json!([]), "{open}");

    // V23: blocked rollback leaves aigit-apply.json -> publish refuses with unfinished_write.
    // Peer deletes a tracked file (`block.ign`), sync writes deletion + updates real index and
    // crashes at `merge_index`, then user puts an ignored `block.ign` in the way so rollback
    // cannot restore it without overwriting the ignored file.
    lab.write(&peer, "block.ign", "tracked\n");
    lab.quiet(&peer, &["land"]);
    lab.quiet(&w, &["sync"]);
    std::fs::remove_file(peer.join("block.ign")).unwrap();
    lab.quiet(&peer, &["land"]);
    let c2 = lab.run(
        &w,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_index")],
        None,
    );
    assert_eq!(c2.code, 86);
    lab.write(&w, ".gitignore", "block.ign\n");
    lab.write(&w, "block.ign", "local-ignored\n");
    let st = lab.run(&w, &["status"], &[], None);
    assert_eq!(st.code, 0, "status must not lock up: {}", st.err);
    let pub_blocked = lab.run(&w, &["publish"], &[], None);
    assert_eq!(
        pub_blocked.code, 1,
        "publish must refuse pending write: {}",
        pub_blocked.out
    );
    assert_eq!(
        pub_blocked.json["error"], "unfinished_write",
        "{}",
        pub_blocked.out
    );
    std::fs::remove_file(w.join("block.ign")).unwrap();
    std::fs::remove_file(w.join(".gitignore")).unwrap();
    lab.quiet(&w, &["sync"]);

    // V24: abandon interrupted before settling rolls back cleanly on sync, and completes on retry.
    lab.set_line(&w, "f.txt", 4, "discard-me");
    lab.quiet(&w, &["publish"]);
    let c3 = lab.run(
        &w,
        &["abandon"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "abandon_before_files"),
        ],
        None,
    );
    assert_eq!(c3.code, 86);
    let gitdir = std::path::PathBuf::from(lab.git(&w, &["rev-parse", "--absolute-git-dir"]));
    assert!(gitdir.join("aigit-apply.json").is_file());
    lab.quiet(&w, &["sync"]);
    assert!(!gitdir.join("aigit-apply.json").is_file());
    assert_eq!(lab.line(&w, "f.txt", 4), "discard-me");
    lab.quiet(&w, &["abandon"]);
    assert_eq!(lab.line(&w, "f.txt", 4), "4");
    assert_eq!(lab.git(&w, &["rev-parse", "HEAD"]), lab.main());
}

#[test]
fn v31_action_follow_conflict_rolls_back_index_and_clears_journal() {
    let lab = Lab::new("v31-follow-index");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    lab.set_line(&peer, "f.txt", 2, "landed");
    lab.write(&peer, "new.txt", "landed-new\n");
    lab.quiet(&peer, &["land"]);
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();
    lab.no_follow();
    lab.quiet(&peer, &["revert", &l1]);
    let r1 = lab.main();
    lab.git(&repo, &["config", "aigit.follow", "true"]);

    // Interrupt the actual checkout after installing the index. A read-tree
    // run by the user after a before-files interruption belongs to the user.
    let crash = lab.run(
        &repo,
        &["status"],
        &[("AIGIT_FAILPOINT", "main_checkout_after_index")],
        None,
    );
    assert_eq!(crash.code, 86);
    assert_eq!(lab.branch_main(), l1);
    assert_eq!(
        lab.git(&repo, &["write-tree"]),
        lab.git(&repo, &["rev-parse", &format!("{r1}^{{tree}}")])
    );
    assert!(!repo.join("new.txt").exists());
    lab.set_line(&repo, "f.txt", 2, "user-edit-on-f");

    assert_eq!(lab.quiet(&repo, &["status"])["unfinished_write"], true);
    let sy = lab.run(&repo, &["sync"], &[], None);
    assert_eq!(sy.code, 1, "{}", sy.out);
    assert_eq!(sy.json["pending"], json!(["f.txt"]), "{}", sy.out);
    assert!(!lab.data().join("mainhook.json").exists());
    assert_eq!(lab.line(&repo, "f.txt", 2), "user-edit-on-f");
    assert!(repo.join("new.txt").is_file());
    let porcelain = lab.status(&repo);
    assert!(
        !porcelain.lines().any(|l| l.starts_with("D  ")),
        "index must roll back to HEAD so no fake staged deletion remains: {porcelain}"
    );
}
