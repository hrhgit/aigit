//! Recovery of a write step interrupted after the ref moved (`merge_head`):
//! recovery finishes by evidence on the recorded branch, never rolls the
//! files back under a successor commit, and keeps the scene when the evidence
//! is not enough (docs/core/workdir.md "并入主干"; the cases without enough
//! evidence are in `recover_unsettled.rs`).

use crate::common;
use crate::common::Lab;
use std::path::{Path, PathBuf};

fn gitdir(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"]))
}

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

/// B lands `f=peer` on line 1; A's `sync` dies right after its ref moved.
fn crashed_after_ref(name: &str) -> (Lab, PathBuf, PathBuf) {
    let lab = Lab::new(name);
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.set_line(&b, "f.txt", 1, "peer");
    lab.quiet(&b, &["land"]);
    let crash = lab.run(
        &a,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_head")],
        None,
    );
    assert_eq!(crash.code, 86, "{} {}", crash.out, crash.err);
    assert!(gitdir(&lab, &a).join("aigit-apply.json").is_file());
    assert_eq!(lab.line(&a, "f.txt", 1), "peer");
    (lab, a, b)
}

fn commit_g(lab: &Lab, dir: &Path) {
    lab.write(dir, "g.txt", "mine-g\n");
    lab.git(dir, &["add", "g.txt"]);
    lab.git(dir, &["commit", "-qm", "g"]);
}

/// The directory still carries `f=peer` in HEAD, index and files.
fn assert_keeps_peer(lab: &Lab, dir: &Path, at: &str) {
    assert_eq!(head(lab, dir), at);
    assert_eq!(lab.line(dir, "f.txt", 1), "peer");
    let staged = lab.git(dir, &["show", ":f.txt"]);
    assert_eq!(staged.lines().next(), Some("peer"), "{staged}");
    assert_eq!(lab.git(dir, &["status", "--porcelain"]), "");
}

fn land_keeps_peer(lab: &Lab, dir: &Path) {
    let landed = lab.quiet(dir, &["land"]);
    assert!(common::landed(&landed), "{landed}");
    assert_eq!(lab.main_line("f.txt", 1), "peer");
    assert_eq!(lab.on_main("g.txt"), "mine-g");
}

// Successor commit on the same branch, and on a branch switched to afterwards:
// both prove the step finished, so recovery only runs the tail, twice.
#[test]
fn successor_commit_after_merge_head_keeps_peer_through_publish_and_land() {
    for switch in [false, true] {
        let (lab, a, _b) = crashed_after_ref(if switch {
            "ref-moved-switch"
        } else {
            "ref-moved-commit"
        });
        if switch {
            lab.git(&a, &["checkout", "-q", "-b", "feat"]);
        }
        commit_g(&lab, &a);
        let g = head(&lab, &a);
        for _ in 0..2 {
            lab.quiet(&a, &["publish"]);
            assert_keeps_peer(&lab, &a, &g);
        }
        assert!(!gitdir(&lab, &a).join("aigit-apply.json").exists());
        land_keeps_peer(&lab, &a);
    }
}

// A's own commit makes the step write a catch-up merge commit; the successor
// sits on that merge commit's first-parent line.
#[test]
fn successor_of_catch_up_merge_commit_keeps_peer() {
    let lab = Lab::new("ref-moved-merge-commit");
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.write(&a, "h.txt", "own-h\n");
    lab.git(&a, &["add", "h.txt"]);
    lab.git(&a, &["commit", "-qm", "own h"]);
    lab.set_line(&b, "f.txt", 1, "peer");
    lab.quiet(&b, &["land"]);
    let crash = lab.run(
        &a,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_head")],
        None,
    );
    assert_eq!(crash.code, 86);
    assert_eq!(common::parents(&lab, &head(&lab, &a)).len(), 2);
    commit_g(&lab, &a);
    let g = head(&lab, &a);
    for _ in 0..2 {
        lab.quiet(&a, &["sync"]);
        assert_keeps_peer(&lab, &a, &g);
    }
    land_keeps_peer(&lab, &a);
    assert_eq!(lab.on_main("h.txt"), "own-h");
}

fn interrupt_after_staging(lab: &Lab, a: &Path) {
    let base = head(lab, a);
    let crash = lab.run(
        a,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_index")],
        None,
    );
    assert_eq!(crash.code, 86, "{} {}", crash.out, crash.err);
    assert_eq!(head(lab, a), base);
}

#[test]
fn ordinary_commit_consumes_the_installed_index_before_the_ref_moves() {
    let lab = Lab::new("ref-not-moved-commit");
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.set_line(&b, "f.txt", 1, "peer");
    lab.quiet(&b, &["land"]);
    let target = lab.main();
    interrupt_after_staging(&lab, &a);
    commit_g(&lab, &a);
    let g = head(&lab, &a);
    let st = lab.quiet(&a, &["status", "--no-plugins"]);
    assert_eq!(st["unfinished_write_detail"]["verdict"], "received", "{st}");
    assert_keeps_peer(&lab, &a, &g);
    lab.quiet(&a, &["publish"]);
    let joined = head(&lab, &a);
    assert_eq!(common::parents(&lab, &joined), [g, target]);
    assert_keeps_peer(&lab, &a, &joined);
    lab.quiet(&a, &["publish"]);
    assert_keeps_peer(&lab, &a, &joined);
    land_keeps_peer(&lab, &a);
}

#[test]
fn peer_revert_after_interruption_applies_only_to_the_directory_that_received_it() {
    let lab = Lab::new("received-before-revert");
    lab.no_follow();
    let (a, b, independent) = (lab.connect("a"), lab.connect("b"), lab.connect("other"));
    lab.write(&b, "prep.txt", "peer\n");
    lab.quiet(&b, &["land"]);
    let target = lab.main();
    interrupt_after_staging(&lab, &a);
    lab.write(&independent, "prep.txt", "peer\n");
    lab.git(&independent, &["add", "prep.txt"]);
    for dir in [&a, &independent] {
        commit_g(&lab, dir);
    }
    let own = head(&lab, &a);
    lab.quiet(&lab.repo(), &["revert", &target]);
    lab.quiet(&a, &["publish"]);
    assert_eq!(common::parents(&lab, &head(&lab, &a)), [own, target]);
    assert_eq!(lab.status(&a), "");
    lab.quiet(&a, &["sync"]);
    assert!(!a.join("prep.txt").exists());
    assert_eq!(lab.status(&a), "");
    lab.quiet(&independent, &["sync"]);
    assert_eq!(lab.read(&independent, "prep.txt"), "peer\n");
    assert!(common::landed(&lab.quiet(&a, &["land"])));
    assert_eq!(lab.on_main("g.txt"), "mine-g");
    assert_ne!(
        lab.git_code(&a, &["cat-file", "-e", "refs/aigit/main:prep.txt"])
            .0,
        0
    );
}

#[test]
fn commit_only_unrelated_path_leaves_the_step_to_roll_back() {
    let lab = Lab::new("not-received-only");
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.set_line(&b, "f.txt", 1, "peer");
    lab.quiet(&b, &["land"]);
    interrupt_after_staging(&lab, &a);
    lab.write(&a, "g.txt", "mine-g\n");
    lab.git(&a, &["commit", "-qm", "g", "--only", "g.txt"]);
    let own = head(&lab, &a);
    for _ in 0..2 {
        lab.quiet(&a, &["publish"]);
        assert_eq!(head(&lab, &a), own);
        assert_eq!(lab.line(&a, "f.txt", 1), "1");
        assert_eq!(lab.read(&a, "g.txt"), "mine-g\n");
        assert_eq!(lab.status(&a), "");
    }
    land_keeps_peer(&lab, &a);
}

#[test]
fn received_step_preserves_later_staging_and_edits_through_another_interruption() {
    let lab = Lab::new("received-edits");
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.write(&b, "prep.txt", "peer\n");
    std::fs::remove_file(b.join("f.txt")).unwrap();
    lab.quiet(&b, &["land"]);
    interrupt_after_staging(&lab, &a);
    commit_g(&lab, &a);
    lab.write(&a, "prep.txt", "committed later\n");
    lab.git(&a, &["commit", "-qam", "edit after receipt"]);
    let own = head(&lab, &a);
    lab.write(&a, "prep.txt", "staged\n");
    lab.git(&a, &["add", "prep.txt"]);
    lab.write(&a, "prep.txt", "later\n");
    let crash = lab.run(
        &a,
        &["publish"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "ref_recorded"),
        ],
        None,
    );
    assert_eq!(crash.code, 86, "{} {}", crash.out, crash.err);
    lab.quiet(&a, &["publish"]);
    assert_eq!(common::parents(&lab, &head(&lab, &a)), [own, lab.main()]);
    assert_eq!(lab.git(&a, &["show", "HEAD:prep.txt"]), "committed later");
    assert_eq!(lab.git(&a, &["show", ":prep.txt"]), "staged");
    assert_eq!(lab.read(&a, "prep.txt"), "later\n");
    assert!(!a.join("f.txt").exists());
    assert!(!gitdir(&lab, &a).join("aigit-apply.json").exists());
}

#[test]
fn commit_on_main_after_checkout_keeps_the_user_commit_and_the_exact_target() {
    let lab = Lab::new("main-received-commit");
    lab.no_follow();
    let repo = lab.repo();
    let b = lab.connect("b");
    lab.set_line(&b, "f.txt", 1, "peer");
    lab.quiet(&b, &["land"]);
    let target = lab.main();
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let crash = lab.run(
        &repo,
        &["status"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "main_checkout_after_index"),
        ],
        None,
    );
    assert_eq!(crash.code, 86, "{} {}", crash.out, crash.err);
    lab.no_follow();
    lab.write(&repo, "g.txt", "mine-g\n");
    lab.git(&repo, &["add", "g.txt"]);
    lab.git(
        &repo,
        &["-c", "core.hooksPath=disabled", "commit", "-qm", "mine"],
    );
    let own = head(&lab, &repo);
    lab.quiet(&repo, &["sync"]);
    let joined = head(&lab, &repo);
    // Intake keeps the original trunk as first parent. Its second parent
    // is the recovered branch, which joined the user's commit to that trunk.
    let intake = common::parents(&lab, &joined);
    assert_eq!(intake.len(), 2);
    assert_eq!(intake[0], target);
    assert_eq!(common::parents(&lab, &intake[1]), [own, target]);
    assert_keeps_peer(&lab, &repo, &joined);
    assert_eq!(lab.main(), joined);
    assert_eq!(lab.on_main("g.txt"), "mine-g");
    assert!(!lab.data().join("mainhook.json").exists());
}

#[test]
fn partial_commit_keeps_the_scene_and_offers_recovery() {
    let lab = Lab::new("received-partial");
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.set_line(&b, "f.txt", 1, "peer");
    lab.write(&b, "prep.txt", "peer\n");
    lab.quiet(&b, &["land"]);
    interrupt_after_staging(&lab, &a);
    lab.git(&a, &["commit", "-qm", "one", "--only", "f.txt"]);
    let own = head(&lab, &a);
    let result = lab.run(&a, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(result.json["error"], "unfinished_write", "{}", result.out);
    assert_eq!(result.json["data"]["reason"], "unsettled");
    assert_eq!(lab.quiet(&a, &["sync", "--recover"])["executed"], false);
    assert_eq!(head(&lab, &a), own);
    assert_eq!(lab.line(&a, "f.txt", 1), "peer");
    assert_eq!(lab.git(&a, &["show", ":prep.txt"]), "peer");
    assert_eq!(lab.read(&a, "prep.txt"), "peer\n");
    assert!(gitdir(&lab, &a).join("aigit-apply.json").is_file());
}
