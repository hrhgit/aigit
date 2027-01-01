//! Real Git writers on both sides of the snapshot and installation boundary.
use super::{head, peer_lands, pending_sync, staged};
use crate::common::{LINES, Lab, MAIN, Run};
use std::fs;
use std::path::Path;

pub(super) fn at_pause(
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
fn editing_after_file_write_never_stages_the_new_worktree_bytes() {
    let (lab, a, _) = pending_sync("dirty-before-refresh");
    let repo = lab.repo();
    lab.quiet(&lab.root.join("b"), &["sync"]);
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let result = at_pause(
        &lab,
        &repo,
        &["queue", "run"],
        "catch_up_before_finalize",
        "",
        || {
            assert_eq!(lab.line(&a, "f.txt", 1), "peer");
            lab.write(&a, "f.txt", "new local edit\n");
        },
    );
    assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    assert_eq!(head(&lab, &a), lab.main());
    assert_eq!(
        staged(&lab, &a, "f.txt"),
        lab.git(&a, &["show", "HEAD:f.txt"])
    );
    assert_eq!(lab.read(&a, "f.txt"), "new local edit\n");
    assert_eq!(lab.status(&a), " M f.txt");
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
        assert!(
            !gd.join("aigit-index.install").exists(),
            "publish-only recovery must clear stale aigit-index.install"
        );
        lab.quiet(&a, &["sync"]);
        assert_eq!(head(&lab, &a), lab.main());
        assert_eq!(lab.status(&a), "");
    }
}

#[test]
fn git_add_lock_race_and_foreign_names_stay_untouched() {
    let (lab, a, gd) = pending_sync("foreign-names-and-lock");
    let lock = gd.join("index.lock");
    let install = gd.join("aigit-index.install");

    // 1) Foreign index.lock without aigit-index.owner + foreign dirs/symlink for our names.
    fs::write(&lock, "foreign-git-lock").unwrap();
    fs::create_dir(&install).unwrap();
    fs::write(install.join("keep.txt"), "foreign-dir-entry").unwrap();
    let owner = gd.join("aigit-index.owner");
    fs::create_dir(&owner).unwrap();
    fs::write(owner.join("keep.txt"), "foreign-owner-dir").unwrap();
    lab.quiet(&a, &["publish"]);
    assert_eq!(fs::read_to_string(&lock).unwrap(), "foreign-git-lock");
    assert_eq!(
        fs::read_to_string(install.join("keep.txt")).unwrap(),
        "foreign-dir-entry"
    );
    assert_eq!(
        fs::read_to_string(owner.join("keep.txt")).unwrap(),
        "foreign-owner-dir"
    );
    fs::remove_dir_all(&owner).unwrap();
    fs::remove_dir_all(&install).unwrap();
    #[cfg(unix)]
    {
        let target = lab.root.join("foreign-target.txt");
        fs::write(&target, "foreign-link-target").unwrap();
        std::os::unix::fs::symlink(&target, &install).unwrap();
        lab.quiet(&a, &["publish"]);
        assert!(
            fs::symlink_metadata(&install)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "foreign-link-target");
        fs::remove_file(&lock).unwrap();
        let blocked = lab.run(&a, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(blocked.code, 1, "{}", blocked.out);
        assert!(
            fs::symlink_metadata(&install)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "foreign-link-target");
        fs::remove_file(&install).unwrap();
        lab.quiet(&a, &["publish"]);
    }
    #[cfg(not(unix))]
    fs::remove_file(&lock).unwrap();

    // 2) After index_before_install, real `git add` takes the index and leaves a foreign lock.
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
    assert!(install.is_file());
    fs::remove_file(&lock).unwrap();
    lab.git(&a, &["add", "f.txt"]);
    fs::write(&lock, "real-git-add").unwrap();

    lab.quiet(&a, &["publish"]);
    assert_eq!(fs::read_to_string(&lock).unwrap(), "real-git-add");
    assert!(!gd.join("aigit-index.owner").exists());
    assert!(!gd.join("aigit-apply.json").exists());
    assert!(!install.exists());
    fs::remove_file(&lock).unwrap();
    assert_eq!(staged(&lab, &a, "f.txt").lines().next(), Some("peer"));

    // Subsequent sync where staged f.txt already matches main (empty index records) stays clean.
    lab.quiet(&a, &["sync"]);
    assert_eq!(head(&lab, &a), lab.main());
    assert!(!install.exists());
    assert!(!lock.exists());
}

#[test]
fn interrupted_install_recovery_retry_keeps_proof_until_cleared() {
    let lab = Lab::new("install-recovery-retry");
    let repo = lab.repo();
    lab.write(&repo, ".gitignore", "old.txt\n");
    lab.write(&repo, "old.txt", "tracked-old\n");
    lab.git(&repo, &["add", ".gitignore"]);
    lab.git(&repo, &["add", "-f", "old.txt"]);
    lab.git(&repo, &["commit", "-qm", "track ignored old.txt"]);
    lab.quiet(&repo, &["status", "--no-plugins"]);
    lab.no_follow();

    let (a, b) = (lab.connect("a"), lab.connect("b"));
    let gd = std::path::PathBuf::from(lab.git(&a, &["rev-parse", "--absolute-git-dir"]));
    fs::remove_file(b.join("old.txt")).unwrap();
    peer_lands(&lab, &b, "f.txt", 1);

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
    assert!(gd.join("aigit-index.install").is_file());

    // Simulate user taking index after crash and blocking worktree rollback with ignored old.txt.
    fs::remove_file(gd.join("index.lock")).unwrap();
    lab.git(&a, &["add", "f.txt"]);
    lab.git(&a, &["rm", "--cached", "-q", "old.txt"]);
    lab.write(&a, "old.txt", "keep-ignored\n");

    let blocked = lab.run(&a, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(blocked.code, 1, "{}", blocked.out);
    assert_eq!(blocked.json["error"], "unfinished_write", "{}", blocked.out);
    assert!(gd.join("aigit-apply.json").is_file());
    assert!(
        gd.join("aigit-index.install").is_file(),
        "failed recovery retry must keep aigit-index.install proof"
    );
    assert_eq!(lab.read(&a, "old.txt"), "keep-ignored\n");
    assert_eq!(staged(&lab, &a, "f.txt").lines().next(), Some("peer"));

    // Remove the blocker: retry succeeds, preserves user's staged f.txt, and clears install proof.
    fs::remove_file(a.join("old.txt")).unwrap();
    lab.quiet(&a, &["publish"]);
    assert!(!gd.join("aigit-apply.json").exists());
    assert!(!gd.join("aigit-index.install").exists());
    assert!(!gd.join("aigit-index.owner").exists());
    assert_eq!(lab.read(&a, "old.txt"), "tracked-old\n");
    assert_eq!(staged(&lab, &a, "f.txt").lines().next(), Some("peer"));
    let st = lab.quiet(&a, &["status", "--no-plugins"]);
    assert_eq!(st["unfinished_write"], false, "{st}");
}

#[test]
fn mainhook_index_before_install_publish_clears_install_and_keeps_foreign_lock() {
    let lab = Lab::new("mainhook-index-install");
    let repo = lab.repo();
    lab.no_follow();
    peer_lands(&lab, &lab.connect("peer"), "f.txt", 1);
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let crash = lab.run(
        &repo,
        &["status"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "index_before_install"),
        ],
        None,
    );
    assert_eq!(crash.code, 86);
    lab.no_follow();
    let main_gd = repo.join(".git");
    assert!(lab.data().join("mainhook.json").is_file());
    assert!(main_gd.join("aigit-index.install").is_file());
    fs::remove_file(main_gd.join("index.lock")).unwrap();
    lab.git(&repo, &["add", "f.txt"]);
    fs::write(main_gd.join("index.lock"), "foreign-main-lock").unwrap();

    lab.quiet(&repo, &["publish"]);
    assert_eq!(
        fs::read_to_string(main_gd.join("index.lock")).unwrap(),
        "foreign-main-lock"
    );
    assert!(!lab.data().join("mainhook.json").exists());
    assert!(!main_gd.join("aigit-index.owner").exists());
    assert!(!main_gd.join("aigit-index.install").exists());
    fs::remove_file(main_gd.join("index.lock")).unwrap();
    assert_eq!(staged(&lab, &repo, "f.txt").lines().next(), Some("peer"));
}

#[test]
fn unsettled_recover_and_orphan_install_preserve_commits_and_foreign_lock() {
    let (lab, a, gd) = pending_sync("unsettled-index-install");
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
    fs::remove_file(gd.join("index.lock")).unwrap();
    lab.git(&a, &["checkout", "--", "f.txt"]);
    lab.git(&a, &["merge", "-q", "--no-ff", "-m", "manual merge", MAIN]);
    lab.write(&a, "committed.txt", "keep-commit\n");
    lab.git(&a, &["add", "committed.txt"]);
    lab.git(&a, &["commit", "-qm", "user commit"]);
    let committed_head = head(&lab, &a);
    fs::write(gd.join("index.lock"), "foreign-recover-lock").unwrap();

    // Preview before any write command stays read-only: keeps owner, install, journal, foreign lock.
    let preview = lab.quiet(&a, &["sync", "--recover"]);
    assert_eq!(preview["executed"], false, "{preview}");
    assert!(gd.join("aigit-apply.json").is_file());
    assert!(gd.join("aigit-index.owner").is_file());
    assert!(gd.join("aigit-index.install").is_file());
    assert_eq!(
        fs::read_to_string(gd.join("index.lock")).unwrap(),
        "foreign-recover-lock"
    );

    // Direct confirmation clears journal, owner, and install without touching commits or foreign lock.
    let code = preview["recover"]["code"].as_str().unwrap().to_string();
    let done = lab.quiet(&a, &["sync", "--recover", &code]);
    assert_eq!(done["executed"], true, "{done}");
    assert!(!gd.join("aigit-apply.json").exists());
    assert!(!gd.join("aigit-index.owner").exists());
    assert!(!gd.join("aigit-index.install").exists());
    assert_eq!(
        fs::read_to_string(gd.join("index.lock")).unwrap(),
        "foreign-recover-lock"
    );
    fs::remove_file(gd.join("index.lock")).unwrap();
    assert_eq!(head(&lab, &a), committed_head);
    assert_eq!(lab.read(&a, "committed.txt"), "keep-commit\n");

    // Refused publish on unsettled keeps aigit-index.install until confirmed recover.
    let (lab2, a2, gd2) = pending_sync("unsettled-publish-keeps-install");
    assert_eq!(
        lab2.run(
            &a2,
            &["sync"],
            &[
                ("AIGIT_NO_RUNNER", "1"),
                ("AIGIT_FAILPOINT", "index_before_install"),
            ],
            None,
        )
        .code,
        86
    );
    fs::remove_file(gd2.join("index.lock")).unwrap();
    lab2.git(&a2, &["checkout", "--", "f.txt"]);
    lab2.git(&a2, &["merge", "-q", "--no-ff", "-m", "manual merge", MAIN]);
    let refused = lab2.run(&a2, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(refused.code, 1, "{}", refused.out);
    assert_eq!(refused.json["error"], "unfinished_write", "{}", refused.out);
    assert!(gd2.join("aigit-apply.json").is_file());
    assert!(gd2.join("aigit-index.install").is_file());

    // Orphaned regular aigit-index.install with no journal stays on read-only status,
    // and is cleared on writing publish.
    fs::write(gd.join("aigit-index.install"), "orphan").unwrap();
    let st = lab.quiet(&a, &["status", "--no-plugins"]);
    assert_eq!(st["unfinished_write"], false, "{st}");
    assert!(gd.join("aigit-index.install").is_file());
    lab.quiet(&a, &["publish"]);
    assert!(!gd.join("aigit-index.install").exists());
}
