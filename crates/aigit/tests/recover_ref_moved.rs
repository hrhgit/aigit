//! Recovery of a write step interrupted after the ref moved (`merge_head`):
//! recovery finishes by evidence on the recorded branch, never rolls the
//! files back under a successor commit, and keeps the scene when the evidence
//! is not enough (docs/core/workdir.md "并入主干"; the cases without enough
//! evidence are in `recover_unsettled.rs`).
mod common;

use common::Lab;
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

// The ref never moved (`merge_index`), then a commit on top: the step's
// unchanged writes roll back (twice is a no-op), and landing still keeps peer.
#[test]
fn not_started_step_under_new_commit_rolls_back_without_reverting_main() {
    let lab = Lab::new("ref-not-moved-commit");
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.set_line(&b, "f.txt", 1, "peer");
    lab.quiet(&b, &["land"]);
    let base = head(&lab, &a);
    let crash = lab.run(
        &a,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_index")],
        None,
    );
    assert_eq!(crash.code, 86);
    assert_eq!(head(&lab, &a), base);
    commit_g(&lab, &a);
    let g = head(&lab, &a);
    for _ in 0..2 {
        lab.quiet(&a, &["publish"]);
        assert_eq!(head(&lab, &a), g);
        assert_eq!(lab.line(&a, "f.txt", 1), "1");
        assert_eq!(lab.read(&a, "g.txt"), "mine-g\n");
    }
    land_keeps_peer(&lab, &a);
}
