//! Real Git writers on both sides of the snapshot and installation boundary.
use super::{head, peer_lands, pending_sync, staged};
use crate::common::{LINES, Lab, Run};
use std::fs;
use std::path::Path;

fn at_pause(
    lab: &Lab,
    dir: &Path,
    args: &[&str],
    point: &str,
    failpoint: &str,
    during: impl FnOnce(),
) -> Run {
    let gate = lab.root.join(point);
    fs::create_dir(&gate).unwrap();
    let pause = format!("{point}={}", gate.display());
    std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                dir,
                args,
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", &pause),
                    ("AIGIT_FAILPOINT", failpoint),
                ],
                None,
            )
        });
        lab.wait_until(point, || {
            gate.join("reached").exists() || running.is_finished()
        });
        assert!(gate.join("reached").exists(), "{point}");
        during();
        fs::write(gate.join("go"), "").unwrap();
        running.join().unwrap()
    })
}

#[test]
fn concurrent_add_cannot_be_reset_by_an_older_plan() {
    let (lab, a, gd) = pending_sync("add-before-index");
    let before = head(&lab, &a);
    let result = at_pause(&lab, &a, &["sync"], "before_index_write", "", || {
        assert_eq!(lab.line(&a, "f.txt", 1), "peer");
        lab.write(&a, "f.txt", "mine\n");
        lab.git(&a, &["add", "f.txt"]);
    });
    assert_eq!(staged(&lab, &a, "f.txt"), "mine");
    assert_eq!(result.json["error"], "busy", "{}", result.out);
    assert_eq!(head(&lab, &a), before);
    assert!(!gd.join("index.lock").exists());
    for _ in 0..2 {
        lab.quiet(&a, &["publish"]);
        assert_eq!(staged(&lab, &a, "f.txt"), "mine");
        assert_eq!(lab.read(&a, "f.txt"), "mine\n");
    }
}

#[test]
fn concurrent_add_of_the_exact_target_is_not_an_undo_record() {
    let (lab, a, gd) = pending_sync("add-target-before-index");
    let before = head(&lab, &a);
    let result = at_pause(
        &lab,
        &a,
        &["sync"],
        "before_index_write",
        "merge_index",
        || {
            lab.git(&a, &["add", "f.txt"]);
        },
    );
    let mine = lab.git(&a, &["show", "refs/aigit/main:f.txt"]);
    for _ in 0..2 {
        lab.quiet(&a, &["publish"]);
        assert_eq!(staged(&lab, &a, "f.txt"), mine);
        assert_eq!(head(&lab, &a), before);
    }
    assert_eq!(result.json["error"], "busy", "{}", result.out);
    assert!(!gd.join("aigit-apply.json").exists());
}

#[test]
fn concurrent_unrelated_add_survives_sync_and_retry() {
    let (lab, a, gd) = pending_sync("add-unrelated-before-index");
    let result = at_pause(&lab, &a, &["sync"], "before_index_write", "", || {
        lab.write(&a, "g.txt", "unrelated\n");
        lab.git(&a, &["add", "g.txt"]);
        lab.write(&a, "g.txt", "g\n");
    });
    assert_eq!(staged(&lab, &a, "g.txt"), "unrelated");
    assert_eq!(result.json["error"], "busy", "{}", result.out);
    lab.quiet(&a, &["sync"]);
    assert_eq!(head(&lab, &a), lab.main());
    assert_eq!(staged(&lab, &a, "g.txt"), "unrelated");
    assert_eq!(lab.line(&a, "f.txt", 1), "peer");
    assert!(!gd.join("index.lock").exists());
}

#[test]
fn automatic_follow_rechecks_the_preflight_snapshot_after_writing_files() {
    let (lab, a, gd) = pending_sync("follow-add-after-files");
    let repo = lab.repo();
    lab.quiet(&lab.root.join("b"), &["sync"]);
    let before = head(&lab, &a);
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let result = at_pause(
        &lab,
        &repo,
        &["queue", "run"],
        "catch_up_before_finalize",
        "merge_index",
        || {
            assert_eq!(lab.line(&a, "f.txt", 1), "peer");
            lab.git(&a, &["add", "f.txt"]);
            // The paused runner owns aigit-work.lock. Leave a hold for its
            // immediate retry, so only the step under test can hit the gate.
            let holds = gd.join("aigit-hold");
            fs::create_dir_all(&holds).unwrap();
            fs::write(holds.join("inspect"), format!("pid:{}", std::process::id())).unwrap();
        },
    );
    assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    assert_eq!(head(&lab, &a), before);
    lab.quiet(&a, &["publish"]);
    assert_eq!(staged(&lab, &a, "f.txt").lines().next(), Some("peer"));
    assert!(!gd.join("index.lock").exists());
}

#[test]
fn main_checkout_cannot_install_over_a_new_staged_entry() {
    let lab = Lab::new("main-add-during-plan");
    let repo = lab.repo();
    lab.no_follow();
    let before = head(&lab, &repo);
    peer_lands(&lab, &lab.connect("peer"), "f.txt", 1);
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let result = at_pause(&lab, &repo, &["status"], "follow_merge", "", || {
        lab.set_line(&repo, "f.txt", 1, "mine");
        lab.git(&repo, &["add", "f.txt"]);
        lab.write(&repo, "f.txt", LINES);
    });
    assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    lab.no_follow();
    lab.quiet(&repo, &["publish"]);
    assert_eq!(head(&lab, &repo), before);
    assert_eq!(staged(&lab, &repo, "f.txt").lines().next(), Some("mine"));
    assert_eq!(lab.read(&repo, "f.txt"), LINES);
    assert!(!repo.join(".git/index.lock").exists());
}

#[test]
fn concurrent_add_during_recovery_survives_rollback() {
    let (lab, a, gd) = pending_sync("add-before-rollback");
    let crash = lab.run(
        &a,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_index")],
        None,
    );
    assert_eq!(crash.code, 86);
    let result = at_pause(&lab, &a, &["publish"], "before_index_rollback", "", || {
        lab.write(&a, "f.txt", "new stage\n");
        lab.git(&a, &["add", "f.txt"]);
    });
    assert_eq!(staged(&lab, &a, "f.txt"), "new stage");
    if result.code != 0 {
        assert_eq!(result.json["error"], "unfinished_write", "{}", result.out);
        assert!(gd.join("aigit-apply.json").exists());
    }
    lab.quiet(&a, &["publish"]);
    assert_eq!(staged(&lab, &a, "f.txt"), "new stage");
    assert!(!gd.join("aigit-apply.json").exists());
}

#[test]
fn add_before_checkout_is_not_claimed_by_a_crashed_main_step() {
    let lab = Lab::new("main-add-before-checkout");
    lab.no_follow();
    let repo = lab.repo();
    let before = head(&lab, &repo);
    peer_lands(&lab, &lab.connect("peer"), "f.txt", 1);
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let crash = lab.run(
        &repo,
        &["status"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "main_checkout_before_files"),
        ],
        None,
    );
    assert_eq!(crash.code, 86);
    lab.no_follow();
    lab.set_line(&repo, "f.txt", 1, "peer");
    lab.git(&repo, &["add", "f.txt"]);
    lab.write(&repo, "f.txt", LINES);
    for _ in 0..2 {
        lab.quiet(&repo, &["publish"]);
        assert_eq!(head(&lab, &repo), before);
        assert_eq!(staged(&lab, &repo, "f.txt").lines().next(), Some("peer"));
    }
    assert!(!lab.data().join("mainhook.json").exists());
}

#[test]
fn abandon_cannot_reset_an_add_after_its_file_write() {
    let lab = Lab::new("abandon-before-index");
    let a = lab.connect("a");
    lab.write(&a, "f.txt", "discard\n");
    lab.git(&a, &["add", "f.txt"]);
    let result = at_pause(&lab, &a, &["abandon"], "before_index_write", "", || {
        assert_eq!(lab.read(&a, "f.txt"), LINES);
        lab.write(&a, "g.txt", "later\n");
        lab.git(&a, &["add", "g.txt"]);
    });
    assert_eq!(result.json["error"], "busy", "{}", result.out);
    lab.quiet(&a, &["publish"]);
    assert_eq!(staged(&lab, &a, "g.txt"), "later");
    assert_eq!(staged(&lab, &a, "f.txt"), "discard");
}

#[test]
fn busy_index_never_registers_the_users_add_as_our_own() {
    let (lab, a, gd) = pending_sync("busy-index");
    let lock = gd.join("index.lock");
    fs::write(&lock, "other writer").unwrap();
    let result = lab.run(&a, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(result.json["error"], "busy", "{}", result.out);
    assert_eq!(fs::read_to_string(&lock).unwrap(), "other writer");
    let step: serde_json::Value =
        serde_json::from_slice(&fs::read(gd.join("aigit-apply.json")).unwrap()).unwrap();
    assert!(step["index"].is_null(), "{step}");
    fs::remove_file(lock).unwrap();
    lab.git(&a, &["add", "f.txt"]);
    lab.quiet(&a, &["publish"]);
    assert_eq!(staged(&lab, &a, "f.txt").lines().next(), Some("peer"));
}

#[test]
fn interrupted_install_recovers_only_its_own_lock_and_preserves_an_equal_add() {
    for replace_lock in [false, true] {
        let (lab, a, gd) = pending_sync("interrupted-index-install");
        let lock = gd.join("index.lock");
        let crash = lab.run(
            &a,
            &["sync"],
            &[
                ("AIGIT_NO_RUNNER", "1"),
                ("AIGIT_FAILPOINT", "index_before_install"),
            ],
            None,
        );
        assert_eq!(crash.code, 86);
        assert!(lock.exists());
        assert!(gd.join("aigit-apply.json").exists());
        assert_eq!(staged(&lab, &a, "f.txt").lines().next(), Some("1"));
        if replace_lock {
            fs::remove_file(&lock).unwrap();
            lab.git(&a, &["add", "f.txt"]);
            fs::write(&lock, "new owner").unwrap();
        }
        lab.quiet(&a, &["publish"]);
        if replace_lock {
            assert_eq!(fs::read_to_string(&lock).unwrap(), "new owner");
            fs::remove_file(&lock).unwrap();
            assert_eq!(staged(&lab, &a, "f.txt").lines().next(), Some("peer"));
        } else {
            assert!(!lock.exists());
            assert_eq!(staged(&lab, &a, "f.txt").lines().next(), Some("1"));
        }
        assert!(!gd.join("aigit-index.owner").exists());
        assert!(!gd.join("aigit-apply.json").exists());
        lab.quiet(&a, &["sync"]);
        assert_eq!(head(&lab, &a), lab.main());
        assert_eq!(lab.status(&a), "");
    }
}
