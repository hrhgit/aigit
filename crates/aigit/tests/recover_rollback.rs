//! Single-path write-step rollback recovery regression tests
//! (X05, X06, X07, X08, X09, X18, X19, X20, X32).

use crate::common;
use crate::common::Lab;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn gitdir(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"]))
}

fn git_commit_with_fp(lab: &Lab, dir: &Path, msg: &str, fp: &str) {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .args(["commit", "-qm", msg])
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("PATH", common::test_path([lab.root.join("bin")]))
        .env("AIGIT_NO_RUNNER", "1")
        .env("AIGIT_FAILPOINT", fp);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// X05: moved HEAD or branch switch after `merge_files` crash restores `files.from`, never `HEAD`.
#[test]
fn x05_moved_head_and_branch_switch_restore_files_from_not_head() {
    // Case A: clean sync merge crashes at merge_files, user commits unrelated g.txt.
    let lab = Lab::new("x05-moved-head");
    lab.no_follow();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    lab.set_line(&peer, "f.txt", 1, "peer-line-1");
    lab.quiet(&peer, &["land"]);

    lab.set_line(&w1, "f.txt", 5, "MY-UNCOMMITTED-LINE-5");
    lab.write(&w1, "other.txt", "other-content\n");
    lab.git(&w1, &["add", "other.txt"]);
    let cr = lab.run(
        &w1,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_files")],
        None,
    );
    assert_eq!(cr.code, 86);
    lab.git(&w1, &["commit", "-qm", "add other"]);
    lab.quiet(&w1, &["sync"]);
    assert_eq!(lab.line(&w1, "f.txt", 1), "peer-line-1");
    assert_eq!(lab.line(&w1, "f.txt", 5), "MY-UNCOMMITTED-LINE-5");

    // Case B: conflict merge crashes at merge_files, user switches branch.
    let lab2 = Lab::new("x05-branch-switch");
    lab2.no_follow();
    let (w2, peer2) = (lab2.connect("w2"), lab2.connect("peer2"));
    lab2.set_line(&peer2, "f.txt", 2, "peer-line-2");
    lab2.quiet(&peer2, &["land"]);

    lab2.set_line(&w2, "f.txt", 2, "MY-CONFLICTING-WORK");
    let cr2 = lab2.run(
        &w2,
        &["merge"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_files")],
        None,
    );
    assert_eq!(cr2.code, 86);
    assert!(lab2.read(&w2, "f.txt").contains("<<<<<<<"));
    lab2.git(&w2, &["checkout", "-q", "-b", "backup-branch"]);
    let sy2 = lab2.run(&w2, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(sy2.json["pending"], json!(["f.txt"]), "{}", sy2.out);
    assert_eq!(lab2.line(&w2, "f.txt", 2), "MY-CONFLICTING-WORK");
    assert!(!lab2.read(&w2, "f.txt").contains("<<<<<<<"));
}

// X06: crash before files + conflicting edit + transient index.lock never publishes conflict markers.
#[test]
fn x06_writing_crash_with_index_lock_never_publishes_conflict_markers() {
    let lab = Lab::new("x06-index-lock-retry");
    lab.no_follow();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    let gd = gitdir(&lab, &w1);
    let m0 = lab.git(&w1, &["rev-parse", "HEAD"]);
    lab.set_line(&peer, "f.txt", 2, "peer-M1");
    lab.quiet(&peer, &["land"]);
    let m1 = lab.main();

    let cr = lab.run(
        &w1,
        &["sync"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "merge_before_files"),
        ],
        None,
    );
    assert_eq!(cr.code, 86);
    lab.set_line(&w1, "f.txt", 2, "user-conflict");

    fs::write(gd.join("index.lock"), "").unwrap();
    let _ = lab.run(&w1, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    fs::remove_file(gd.join("index.lock")).unwrap();

    let res = lab.run(&w1, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(res.json["pending"], json!(["f.txt"]), "{}", res.out);
    assert_eq!(res.json["unresolved"], json!([]), "{}", res.out);
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), m0);
    assert_ne!(lab.git(&w1, &["rev-parse", "HEAD"]), m1);
    assert!(!lab.read(&w1, "f.txt").contains("<<<<<<<"));
    assert_eq!(lab.line(&w1, "f.txt", 2), "user-conflict");
    if let Some(pub_sha) = res.json["published"].as_str() {
        let shown = lab.git(&lab.repo(), &["show", &format!("{pub_sha}:f.txt")]);
        assert!(!shown.contains("<<<<<<<"), "published markers:\n{shown}");
    }
}

// X07: staged-only content that main also changed is never wiped: the merge
// refuses before writing (index guard), so the crash point is not even reached.
#[test]
fn x07_conflict_before_index_never_wipes_staged_real_index() {
    let lab = Lab::new("x07-staged-kept");
    lab.no_follow();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    lab.set_line(&peer, "f.txt", 2, "peer-f");
    lab.write(&peer, "g.txt", "peer-g\n");
    lab.quiet(&peer, &["land"]);

    lab.set_line(&w1, "f.txt", 2, "STAGED-ONLY-F");
    lab.write(&w1, "g.txt", "STAGED-ONLY-G\n");
    lab.git(&w1, &["add", "f.txt", "g.txt"]);
    lab.set_line(&w1, "f.txt", 2, "WORKTREE-F");

    let cr = lab.run(
        &w1,
        &["merge"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "merge_before_files"),
        ],
        None,
    );
    assert_eq!(cr.code, 1, "{} {}", cr.out, cr.err);
    assert_eq!(cr.json["error"], "blocked", "{}", cr.out);
    assert!(!lab.read(&w1, "f.txt").contains("<<<<<<<"));
    assert_eq!(lab.line(&w1, "f.txt", 2), "WORKTREE-F");
    let _ = lab.run(&w1, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert!(lab.git(&w1, &["show", ":f.txt"]).contains("STAGED-ONLY-F"));
    assert_eq!(lab.git(&w1, &["show", ":g.txt"]), "STAGED-ONLY-G");
}

// X08: mainhook crash at `main_hook_before_ref` + branch switch reports `unfinished_write`
// and rolls back both worktree files and real index in that directory.
#[test]
fn x08_mainhook_branch_switch_reports_unfinished_and_rolls_back_files_and_index() {
    let lab = Lab::new("x08-mainhook-switch");
    let repo = lab.repo();
    lab.no_follow();
    let peer = lab.connect("peer");
    lab.write(&peer, "peer.txt", "peer-only\n");
    lab.set_line(&peer, "f.txt", 2, "peer-M1");
    lab.quiet(&peer, &["land"]);
    let m1 = lab.main();

    lab.write(&repo, "own.txt", "own\n");
    lab.git(&repo, &["add", "own.txt"]);
    git_commit_with_fp(&lab, &repo, "plain C1", "main_hook_before_ref");
    assert!(lab.data().join("mainhook.json").is_file());

    lab.git(&repo, &["checkout", "-q", "-b", "feat"]);
    let st = lab.quiet(&repo, &["status", "--no-plugins"]);
    assert_eq!(st["unfinished_write"], true, "{st}");

    lab.quiet(&repo, &["revert", &m1, "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert!(!lab.data().join("mainhook.json").exists());
    assert!(!repo.join("peer.txt").exists());
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(lab.git(&repo, &["diff", "--cached", "--name-only"]), "");
}

// X09: rollback undoes dir<->file swaps (deletions first, then writes) after moved HEAD.
#[test]
fn x09_dir_to_file_swap_rollback_after_moved_head_restores_directory() {
    let lab = Lab::new("x09-dir-file-swap");
    let repo = lab.repo();
    lab.write(&repo, "slot/a.txt", "a0\n");
    lab.write(&repo, "slot/b.txt", "b0\n");
    lab.git(&repo, &["add", "slot"]);
    lab.git(&repo, &["commit", "-qm", "add slot dir"]);
    lab.quiet(&repo, &["status", "--no-plugins"]);
    lab.no_follow();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));

    fs::remove_dir_all(peer.join("slot")).unwrap();
    lab.write(&peer, "slot", "peer-file-slot\n");
    lab.quiet(&peer, &["land"]);
    let m1 = lab.main();

    let cr = lab.run(
        &w1,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_files")],
        None,
    );
    assert_eq!(cr.code, 86);
    assert!(w1.join("slot").is_file());

    lab.quiet(&repo, &["revert", &m1]);
    lab.write(&w1, "user_g.txt", "g1\n");
    lab.git(&w1, &["add", "user_g.txt"]);
    lab.git(&w1, &["commit", "-qm", "user g"]);

    let sy = lab.quiet(&w1, &["sync"]);
    assert_eq!(sy["pending"], json!([]), "{sy}");
    assert!(w1.join("slot").is_dir());
    assert_eq!(lab.read(&w1, "slot/a.txt"), "a0\n");
    assert_eq!(lab.read(&w1, "slot/b.txt"), "b0\n");
}

// X18: crash at `merge_files` followed by a new edit never closes the dirty change or drops publish.
#[test]
fn x18_merge_files_crash_then_edit_never_closes_dirty_change_or_drops_publish() {
    let lab = Lab::new("x18-publish-dirty");
    let repo = lab.repo();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    lab.quiet(&w1, &["hold", "t", "--for", "60"]);
    lab.set_line(&w1, "f.txt", 2, "v1");
    let p1 = lab.quiet(&w1, &["publish"]);
    let c1 = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        lab.request(json!({"op":"enqueue","change":c1,"version":p1["published"]}))
            .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    lab.write(&peer, "h.txt", "peer-h\n");
    lab.quiet(&peer, &["land"]);
    lab.quiet(&w1, &["hold", "t", "--release"]);

    let cr = lab.run(
        &w1,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_files")],
        None,
    );
    assert_eq!(cr.code, 86);
    lab.write(&w1, "g.txt", "UNPUBLISHED-USER-EDIT\n");

    let pub2 = lab.quiet(&w1, &["publish"]);
    assert!(pub2["closed"].is_null(), "{pub2}");
    assert!(pub2["published"].is_string(), "{pub2}");
    assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "open");
}

// X19: crash at `merge_index` + branch switch rolls back real index entries written by step,
// while preserving unrelated staged entries.
#[test]
fn x19_merge_index_crash_then_branch_switch_rolls_back_real_index() {
    let lab = Lab::new("x19-merge-index-switch");
    lab.no_follow();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    lab.write(&peer, "peer.txt", "peer-new\n");
    lab.set_line(&peer, "f.txt", 2, "peer-M1");
    lab.quiet(&peer, &["land"]);

    lab.write(&w1, "keep.txt", "staged-unrelated\n");
    lab.git(&w1, &["add", "keep.txt"]);
    let cr = lab.run(
        &w1,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_index")],
        None,
    );
    assert_eq!(cr.code, 86);

    lab.git(&w1, &["checkout", "-q", "-b", "feat"]);
    lab.quiet(&w1, &["publish"]);
    assert!(!w1.join("peer.txt").exists());
    assert_eq!(lab.line(&w1, "f.txt", 2), "2");
    assert_eq!(
        lab.git(&w1, &["diff", "--cached", "--name-only"]),
        "keep.txt"
    );
}

// X20: interrupted abandon rolls back instead of half-closing with dirty real index.
#[test]
fn x20_abandon_crash_rolls_back_cleanly_without_half_closing_or_dirty_index() {
    // 13a: HEAD != main + merge_files crash + git reset --soft M0.
    let lab = Lab::new("x20-abandon-soft");
    let repo = lab.repo();
    lab.no_follow();
    let m0 = lab.main();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "c1-edit");
    lab.git(&w1, &["add", "f.txt"]);
    lab.git(&w1, &["commit", "-qm", "local C1"]);
    let cid = lab.quiet(&w1, &["publish"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let cr = lab.run(
        &w1,
        &["abandon"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_files")],
        None,
    );
    assert_eq!(cr.code, 86);
    lab.git(&w1, &["reset", "--soft", &m0]);
    lab.quiet(&w1, &["sync"]);
    assert_eq!(lab.ok(&repo, &["show", &cid])["change"]["state"], "open");
    assert_eq!(lab.line(&w1, "f.txt", 2), "c1-edit");

    // 13b: HEAD == main + staged f.txt + merge_files crash + branch switch.
    let lab2 = Lab::new("x20-abandon-switch");
    let repo2 = lab2.repo();
    lab2.no_follow();
    let w2 = lab2.connect("w2");
    lab2.set_line(&w2, "f.txt", 2, "abandoned-staged");
    lab2.git(&w2, &["add", "f.txt"]);
    let cid2 = lab2.quiet(&w2, &["publish"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let cr2 = lab2.run(
        &w2,
        &["abandon"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_files")],
        None,
    );
    assert_eq!(cr2.code, 86);
    lab2.git(&w2, &["checkout", "-q", "-b", "other"]);
    lab2.quiet(&w2, &["sync"]);
    assert_eq!(lab2.ok(&repo2, &["show", &cid2])["change"]["state"], "open");
    assert_eq!(lab2.line(&w2, "f.txt", 2), "abandoned-staged");
}

// Abandon interrupted after the ref moved: files, index and ref are written, so
// recovery only finishes the tail (close the change) instead of rolling the files
// back under a HEAD that already sits on main.
#[test]
fn abandon_crash_after_ref_moved_finishes_instead_of_rolling_back() {
    let lab = Lab::new("abandon-after-ref");
    let repo = lab.repo();
    lab.no_follow();
    let m0 = lab.main();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "c1-edit");
    lab.git(&w1, &["add", "f.txt"]);
    lab.git(&w1, &["commit", "-qm", "local C1"]);
    let cid = lab.quiet(&w1, &["publish"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let cr = lab.run(
        &w1,
        &["abandon"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "abandon_after_ref"),
        ],
        None,
    );
    assert_eq!(cr.code, 86);
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), m0);
    lab.quiet(&w1, &["sync"]);
    assert_eq!(lab.ok(&repo, &["show", &cid])["change"]["state"], "closed");
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), m0);
    assert_eq!(lab.line(&w1, "f.txt", 2), "2");
    assert_eq!(lab.git(&w1, &["status", "--porcelain"]), "");
    assert!(!gitdir(&lab, &w1).join("aigit-apply.json").exists());
}

// X32: journal stays until tail succeeds, and stays when rollback is blocked by index.lock.
#[test]
fn x32_tail_failure_and_blocked_rollback_preserve_journal() {
    // Part A: crash in tail (`close_forget`) after `merge_head` preserves `aigit-apply.json`.
    let lab = Lab::new("x32-tail-order");
    let repo = lab.repo();
    lab.no_follow();
    let w1 = lab.connect("w1");
    let gd = gitdir(&lab, &w1);
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let c1 = lab.change(&w1);

    let cr1 = lab.run(
        &w1,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_head")],
        None,
    );
    assert_eq!(cr1.code, 86);
    assert!(gd.join("aigit-apply.json").is_file());

    let cr2 = lab.run(
        &w1,
        &["sync"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "close_forget"),
        ],
        None,
    );
    assert_eq!(cr2.code, 86);
    assert!(
        gd.join("aigit-apply.json").is_file(),
        "journal must remain when tail fails before completion"
    );

    lab.quiet(&w1, &["sync"]);
    assert!(!gd.join("aigit-apply.json").exists());
    assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "closed");

    // Part B: rollback blocked by `index.lock` keeps journal and returns unfinished_write.
    let lab2 = Lab::new("x32-rollback-busy");
    lab2.no_follow();
    let (w2, peer2) = (lab2.connect("w2"), lab2.connect("peer2"));
    let gd2 = gitdir(&lab2, &w2);
    lab2.set_line(&peer2, "f.txt", 2, "peer-M1");
    lab2.quiet(&peer2, &["land"]);
    let cr3 = lab2.run(
        &w2,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_index")],
        None,
    );
    assert_eq!(cr3.code, 86);
    fs::write(gd2.join("index.lock"), "").unwrap();
    let blocked = lab2.run(&w2, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(blocked.code, 1, "{}", blocked.out);
    assert_eq!(blocked.json["error"], "unfinished_write", "{}", blocked.out);
    assert!(gd2.join("aigit-apply.json").is_file());
    fs::remove_file(gd2.join("index.lock")).unwrap();
    lab2.quiet(&w2, &["sync"]);
    assert!(!gd2.join("aigit-apply.json").exists());
}
