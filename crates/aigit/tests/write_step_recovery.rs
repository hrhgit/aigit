//! Two-phase WriteStep recovery, moved-HEAD rollback, read-only status,
//! and abandon ordering / index.lock consistency (W02, W03, W05, W07, W08, W22, W23, W25).
mod common;

use common::Lab;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn gitdir(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"]))
}

#[test]
fn w02_same_head_abandon_written_phase_preserves_later_edits_and_staged_files() {
    for reapplied in [false, true] {
        let lab = Lab::new(if reapplied {
            "w02-abandon-reapply"
        } else {
            "w02-abandon-new-staged"
        });
        let repo = lab.repo();
        lab.write(&repo, "h.txt", "h0\n");
        lab.git(&repo, &["add", "h.txt"]);
        lab.git(&repo, &["commit", "-qm", "add h"]);
        lab.quiet(&repo, &["status", "--no-plugins"]);
        let w1 = lab.connect("w1");
        let gd = gitdir(&lab, &w1);

        lab.set_line(&w1, "f.txt", 2, "abandoned-work");
        lab.quiet(&w1, &["publish"]);
        let crash = lab.run(
            &w1,
            &["abandon"],
            &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_files")],
            None,
        );
        assert_eq!(crash.code, 86);
        assert!(gd.join("aigit-apply.json").is_file());
        assert_eq!(lab.line(&w1, "f.txt", 2), "2");

        if reapplied {
            lab.set_line(&w1, "f.txt", 2, "abandoned-work");
        } else {
            lab.set_line(&w1, "f.txt", 2, "brand-new-work");
            lab.write(&w1, "h.txt", "h-staged-new\n");
            lab.git(&w1, &["add", "h.txt"]);
        }

        // Read-only status reports unfinished write without mutating files.
        let st = lab.quiet(&w1, &["status", "--no-plugins"]);
        assert_eq!(st["unfinished_write"], true, "{st}");
        assert!(gd.join("aigit-apply.json").is_file());

        // Writing command finishes refs/index/state without touching disk files.
        lab.quiet(&w1, &["sync"]);
        assert!(!gd.join("aigit-apply.json").exists());
        let disk = lab.read(&w1, "f.txt");
        assert!(!disk.contains("<<<<<<<"), "{disk}");
        if reapplied {
            assert_eq!(lab.line(&w1, "f.txt", 2), "abandoned-work");
        } else {
            assert_eq!(lab.line(&w1, "f.txt", 2), "brand-new-work");
            assert_eq!(lab.git(&w1, &["show", ":h.txt"]), "h-staged-new");
        }
    }
}

#[test]
fn w03_written_phase_conflict_merge_and_adopt_do_not_double_merge_user_edits() {
    // Part A: Conflict merge crashes at merge_files, user resolves markers -> sync finishes cleanly.
    let lab = Lab::new("w03-merge-written");
    lab.no_follow();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    lab.set_line(&peer, "f.txt", 2, "peer-line2");
    lab.quiet(&peer, &["land"]);
    let p1 = lab.main();
    lab.set_line(&w1, "f.txt", 2, "w1-line2");
    let crash = lab.run(
        &w1,
        &["merge"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_files")],
        None,
    );
    assert_eq!(crash.code, 86);
    assert!(lab.read(&w1, "f.txt").contains("<<<<<<<"));

    lab.set_line(&w1, "f.txt", 2, "resolved-clean");
    lab.quiet(&w1, &["sync"]);
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), p1);
    assert_eq!(lab.line(&w1, "f.txt", 2), "resolved-clean");
    assert!(!lab.read(&w1, "f.txt").contains("<<<<<<<"));

    // Part B: Clean adopt crashes at merge_files, user edits v3 -> sync keeps v3 cleanly.
    let lab2 = Lab::new("w03-adopt-written");
    let repo2 = lab2.repo();
    let (a1, a2) = (lab2.connect("a1"), lab2.connect("a2"));
    lab2.set_line(&a1, "f.txt", 2, "v1");
    let pub1 = lab2.quiet(&a1, &["publish"]);
    let cid = pub1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = pub1["published"].as_str().unwrap().to_string();
    let base = pub1["base"].as_str().unwrap().to_string();
    lab2.set_line(&a2, "f.txt", 2, "v2-collab");
    lab2.git(&a2, &["add", "-A"]);
    let t_v2 = lab2.git(&a2, &["write-tree"]);
    let msg = format!("v2\n\nAigit-Change: {cid}\nAigit-Previous: {v1}\n");
    let v2 = lab2.git(&repo2, &["commit-tree", &t_v2, "-p", &base, "-m", &msg]);
    assert_eq!(
        lab2.request(json!({"op":"publish","change":cid,"commit":v2,"expect":{"latest":v1}}))
            .code,
        0
    );
    let crash2 = lab2.run(
        &a1,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_files")],
        None,
    );
    assert_eq!(crash2.code, 86);
    assert_eq!(lab2.line(&a1, "f.txt", 2), "v2-collab");
    lab2.set_line(&a1, "f.txt", 2, "v3-user");
    let synced = lab2.quiet(&a1, &["sync"]);
    assert_eq!(synced["unresolved"], json!([]), "{synced}");
    assert_eq!(lab2.line(&a1, "f.txt", 2), "v3-user");
    assert!(!lab2.read(&a1, "f.txt").contains("<<<<<<<"));
}

#[test]
fn w05_moved_head_after_crash_restores_step_written_paths_to_head_before_follow() {
    let lab = Lab::new("w05-moved-head");
    let repo = lab.repo();
    lab.write(&repo, "old.txt", "old-content\n");
    lab.git(&repo, &["add", "old.txt"]);
    lab.git(&repo, &["commit", "-qm", "add old"]);
    lab.quiet(&repo, &["status", "--no-plugins"]);
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    lab.no_follow();

    fs::remove_file(peer.join("old.txt")).unwrap();
    lab.quiet(&peer, &["land", "-m", "M1 del old", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    // Auto-follow crashes at merge_files after deleting old.txt on w1.
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    lab.quiet(&peer, &["hold", "p", "--for", "60"]);
    lab.quiet(&repo, &["hold", "r", "--for", "60"]);
    let crash = lab.run(
        &repo,
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_files")],
        None,
    );
    assert_eq!(crash.code, 86);
    assert!(!w1.join("old.txt").exists());
    lab.no_follow();

    // Peer M2 re-adds old.txt with new content.
    lab.write(&peer, "old.txt", "M2-readded\n");
    lab.quiet(&peer, &["land", "-m", "M2 readd old", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    // User in w1 commits unrelated g.txt, moving HEAD off M0.
    lab.write(&w1, "g.txt", "user-g\n");
    lab.git(&w1, &["add", "g.txt"]);
    lab.git(&w1, &["commit", "-qm", "user g"]);

    // Sync restores old.txt to HEAD before following M2 cleanly.
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["pending"], json!([]), "{synced}");
    assert_eq!(lab.read(&w1, "old.txt"), "M2-readded\n");
    assert_eq!(lab.read(&w1, "g.txt"), "user-g\n");
}

#[test]
fn w07_w08_merge_index_and_replay_recovery_keep_index_and_trunk_main_consistent() {
    // W07: Action::Merge crash at merge_index + conflicting user edit keeps index == HEAD.
    let lab = Lab::new("w07-merge-index");
    lab.no_follow();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    lab.set_line(&peer, "f.txt", 2, "peer-f2");
    lab.write(&peer, "added.txt", "peer-added\n");
    lab.quiet(&peer, &["land"]);
    let p1 = lab.main();
    let crash = lab.run(
        &w1,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_index")],
        None,
    );
    assert_eq!(crash.code, 86);
    lab.set_line(&w1, "f.txt", 2, "user-edit-after-index");
    lab.quiet(&w1, &["sync"]);
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), p1);
    assert_eq!(lab.line(&w1, "f.txt", 2), "user-edit-after-index");
    assert_eq!(lab.git(&w1, &["diff", "--cached", "--name-only"]), "");

    // W08: Action::Replay conflict recovery never sets merging.main to temporary `onto`.
    let lab2 = Lab::new("w08-replay-trunk-main");
    let repo2 = lab2.repo();
    lab2.no_follow();
    let peer2 = lab2.connect("peer");
    lab2.set_line(&peer2, "f.txt", 2, "peer-M1");
    lab2.quiet(&peer2, &["land"]);
    let m1 = lab2.main();
    lab2.write(&repo2, "g.txt", "g-C1\n");
    lab2.git(&repo2, &["add", "g.txt"]);
    // Crash in Writing phase (`main_checkout_before_files`) then edit f.txt conflictingly.
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(&repo2)
        .args(["commit", "-qm", "plain C1"])
        .env("HOME", &lab2.root)
        .env("GIT_CONFIG_GLOBAL", lab2.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("PATH", common::test_path([lab2.root.join("bin")]))
        .env("AIGIT_FAILPOINT", "main_checkout_before_files");
    assert!(cmd.status().unwrap().success());
    assert!(lab2.data().join("mainhook.json").is_file());
    lab2.set_line(&repo2, "f.txt", 2, "user-conflict");
    let _ = lab2.run(&repo2, &["sync"], &[], None);
    let st = lab2.quiet(&repo2, &["status", "--no-plugins"]);
    assert_eq!(
        st["merging"],
        json!(m1),
        "merging.main must be trunk commit, never onto: {st}"
    );
    lab2.write(&repo2, "f.txt", "1\nresolved\n3\n4\n5\n");
    let done = lab2.quiet(&repo2, &["sync"]);
    assert_eq!(done["pending"], json!([]), "{done}");
    assert_eq!(lab2.line(&repo2, "f.txt", 2), "resolved");
    assert_eq!(lab2.read(&repo2, "g.txt"), "g-C1\n");

    // W08 (written phase): crash at main_hook_before_ref with post-crash edit keeps edit without duplicate C1.
    let lab3 = Lab::new("w08-replay-written-phase");
    let repo3 = lab3.repo();
    lab3.no_follow();
    let peer3 = lab3.connect("peer");
    lab3.set_line(&peer3, "f.txt", 2, "peer-M1");
    lab3.quiet(&peer3, &["land"]);
    lab3.write(&repo3, "g.txt", "g-C1\n");
    lab3.git(&repo3, &["add", "g.txt"]);
    let mut cmd3 = std::process::Command::new("git");
    cmd3.current_dir(&repo3)
        .args(["commit", "-qm", "plain C1"])
        .env("HOME", &lab3.root)
        .env("GIT_CONFIG_GLOBAL", lab3.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("PATH", common::test_path([lab3.root.join("bin")]))
        .env("AIGIT_FAILPOINT", "main_hook_before_ref");
    assert!(cmd3.status().unwrap().success());
    assert!(lab3.data().join("mainhook.json").is_file());
    lab3.set_line(&repo3, "f.txt", 2, "user-edit-after-written");
    let done3 = lab3.quiet(&repo3, &["sync"]);
    assert_eq!(done3["pending"], json!([]), "{done3}");
    assert_eq!(lab3.line(&repo3, "f.txt", 2), "user-edit-after-written");
    assert!(!lab3.read(&repo3, "f.txt").contains("<<<<<<<"));
    let log3 = lab3.git(&repo3, &["log", "--oneline", "-n", "6", "HEAD"]);
    assert_eq!(log3.matches("plain C1").count(), 1, "{log3}");
}

#[test]
fn w22_w23_w25_readonly_status_abandon_ahead_and_index_lock_busy() {
    // W22: Read-only status on unenlisted main checkout with mainhook.json does not write disk or work.json.
    let lab = Lab::new("w22-readonly-status");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    lab.set_line(&peer, "f.txt", 2, "peer-M1");
    lab.quiet(&peer, &["land"]);
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let kill = lab.run(
        &repo,
        &["status"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "main_checkout_before_files"),
        ],
        None,
    );
    assert_eq!(kill.code, 86);
    lab.set_line(&repo, "f.txt", 2, "user-conflict");
    let st_text = lab.text(&repo, &["status", "--no-plugins"]);
    assert!(
        st_text.contains("有一步写盘没做完，运行 aigit sync 接着做"),
        "{st_text}"
    );
    assert!(!repo.join(".git/aigit-work.json").exists());
    assert!(!lab.read(&repo, "f.txt").contains("<<<<<<<"));

    // W23: Abandon from ahead commit crashes at merge_files, HEAD resets & new commit C2 -> clears stale unresolved.
    let lab2 = Lab::new("w23-abandon-ahead");
    lab2.no_follow();
    let w1 = lab2.connect("w1");
    let gd1 = gitdir(&lab2, &w1);
    let m0 = lab2.git(&w1, &["rev-parse", "HEAD"]);
    lab2.set_line(&w1, "f.txt", 2, "c1-edit");
    lab2.git(&w1, &["add", "f.txt"]);
    lab2.git(&w1, &["commit", "-qm", "local C1"]);
    let ab = lab2.run(
        &w1,
        &["abandon"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_files")],
        None,
    );
    assert_eq!(ab.code, 86);
    lab2.git(&w1, &["reset", "--hard", "-q", &m0]);
    let mut wj: Value =
        serde_json::from_slice(&fs::read(gd1.join("aigit-work.json")).unwrap()).unwrap();
    wj["unresolved"] = json!(["f.txt"]);
    fs::write(
        gd1.join("aigit-work.json"),
        serde_json::to_vec(&wj).unwrap(),
    )
    .unwrap();
    lab2.write(&w1, "new_c2.txt", "c2\n");
    lab2.git(&w1, &["add", "new_c2.txt"]);
    lab2.git(&w1, &["commit", "-qm", "new C2"]);
    lab2.quiet(&w1, &["sync"]);
    assert!(!gd1.join("aigit-apply.json").exists());
    assert_eq!(
        lab2.quiet(&w1, &["status", "--no-plugins"])["unresolved"],
        json!([])
    );
    assert!(w1.join("new_c2.txt").is_file());

    // W25: abandon with index.lock held returns error "busy" and keeps change open.
    let lab3 = Lab::new("w25-abandon-index-lock");
    let repo3 = lab3.repo();
    let w3 = lab3.connect("w3");
    let gd3 = gitdir(&lab3, &w3);
    lab3.set_line(&w3, "f.txt", 2, "work-to-abandon");
    let pub3 = lab3.quiet(&w3, &["publish"]);
    let cid3 = pub3["status"]["change"]["id"].as_str().unwrap().to_string();
    fs::write(gd3.join("index.lock"), "locked").unwrap();
    let fail = lab3.run(&w3, &["abandon"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(fail.code, 1, "{}", fail.out);
    assert_eq!(fail.json["error"], "busy", "{}", fail.out);
    let shown = lab3.ok(&repo3, &["show", &cid3]);
    assert_eq!(shown["change"]["state"], "open", "{shown}");
    fs::remove_file(gd3.join("index.lock")).unwrap();
    lab3.quiet(&w3, &["sync"]);
    assert_eq!(
        lab3.ok(&repo3, &["show", &cid3])["change"]["close_reason"],
        "abandoned"
    );
}
