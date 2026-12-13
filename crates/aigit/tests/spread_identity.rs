//! Identity verification guards on automatic `spread` (docs/plan-local/follow/consistency.md F1):
//! after scanning `(root, gitdir)`, if a worktree is replaced, re-ID'd, or moved
//! before/after taking `aigit-work.lock`, `spread` must re-verify center,
//! worktree<->gitdir pairing, and expected stable directory ID inside the lock
//! before entering recovery (`WorkDir::with_lock`).
mod common;

use common::{Lab, strings};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn gitdir_of(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"]))
}

fn brought(run: &Value) -> Vec<String> {
    let name = |dir: String| dir.rsplit(['/', '\\']).next().unwrap_or("").to_string();
    strings(&run["brought"]).into_iter().map(name).collect()
}

/// Ensures a paused child process is released even if an assertion panics.
struct ReleaseGate<'a>(&'a Path);

impl Drop for ReleaseGate<'_> {
    fn drop(&mut self) {
        let _ = fs::write(self.0.join("go"), "");
    }
}

/// Advance `repo` (and `refs/aigit/main`) by one commit while `held_dirs` stay
/// untouched at the previous commit and `repo` is settled at the new `main`.
fn advance_main_via_repo(
    lab: &Lab,
    held_dirs: &[&Path],
    file: &str,
    content: &str,
    line2: &str,
) -> String {
    let repo = lab.repo();
    for dir in held_dirs {
        lab.quiet(dir, &["hold", "pause-spread", "--for", "600"]);
    }
    lab.set_line(&repo, "f.txt", 2, line2);
    lab.write(&repo, file, content);
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", &format!("main-{line2}")]);
    let run = lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(run["ok"], true, "{run}");
    for dir in held_dirs {
        lab.quiet(dir, &["hold", "--release", "pause-spread"]);
    }
    lab.main()
}

/// Plant a genuinely recoverable interrupted `WriteStep` (`aigit-apply.json`,
/// `NotStarted`) that `WorkDir::with_lock` would roll back and delete if entered.
#[allow(clippy::too_many_arguments)]
fn plant_recoverable_journal(
    lab: &Lab,
    wt: &Path,
    gitdir: &Path,
    branch: &str,
    from: &str,
    to: &str,
    staged_file: &str,
    staged_content: &str,
) {
    let from_tree = lab.git(&lab.repo(), &["rev-parse", &format!("{from}^{{tree}}")]);
    let to_tree = lab.git(&lab.repo(), &["rev-parse", &format!("{to}^{{tree}}")]);
    lab.write(wt, staged_file, staged_content);
    let journal = json!({
        "branch": branch,
        "from": from,
        "to": to,
        "files": { "from": from_tree, "to": to_tree },
        "action": "follow",
        "format": 2
    });
    fs::write(
        gitdir.join("aigit-apply.json"),
        serde_json::to_vec(&journal).unwrap(),
    )
    .unwrap();
}

#[test]
fn id_change_after_lock_skips_recovery_and_writes_preserving_scene() {
    let lab = Lab::new("f1-id-after-lock");
    let repo = lab.repo();
    let w2 = lab.connect("w2");
    let w2_gd = gitdir_of(&lab, &w2);
    let m0 = lab.main();

    let m1 = advance_main_via_repo(&lab, &[&w2], "from_main.txt", "main-1\n", "two");
    assert_eq!(head(&lab, &w2), m0);
    assert_eq!(head(&lab, &repo), m1);

    // Plant an interrupted write journal whose file matches `m1` while HEAD is `m0`.
    // If `WorkDir::with_lock` ran, `recover_files` would roll back `from_main.txt`
    // and delete `aigit-apply.json`.
    plant_recoverable_journal(
        &lab,
        &w2,
        &w2_gd,
        "refs/heads/aigit/w2",
        &m0,
        &m1,
        "from_main.txt",
        "main-1\n",
    );

    let gate = lab.root.join("gate-after-lock");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("open_if_free_after_lock={}", gate.display());

    std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                    ("AIGIT_NO_RUNNER", "1"),
                ],
                None,
            )
        });
        let _release = ReleaseGate(&gate);
        lab.wait_until("spread holds w2 lock before in-lock identity check", || {
            gate.join("reached").exists() || running.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "pause point open_if_free_after_lock was never reached"
        );

        // Swap `aigit-dir-id` AFTER precheck passed and AFTER `aigit-work.lock` was taken.
        fs::write(w2_gd.join("aigit-dir-id"), "reassigned-id-after-lock\n").unwrap();

        drop(_release);
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "out={} err={}", r.out, r.err);
        assert!(r.err.trim().is_empty(), "unexpected stderr: {}", r.err);
        assert_eq!(brought(&r.json), [""; 0], "{}", r.out);
    });

    // Scene must be completely preserved: no recovery, no rollback, no catch_up write, no error.
    assert!(
        w2_gd.join("aigit-apply.json").is_file(),
        "in-lock identity mismatch must not enter WorkDir::with_lock recovery"
    );
    assert_eq!(head(&lab, &w2), m0);
    assert_eq!(lab.read(&w2, "from_main.txt"), "main-1\n");
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
    assert_eq!(
        fs::read_to_string(w2_gd.join("aigit-dir-id"))
            .unwrap()
            .trim(),
        "reassigned-id-after-lock"
    );
    assert!(lab.quiet(&w2, &["status"])["catch_up_error"].is_null());

    // Sanity check: a fresh `queue run` scanning the new ID recovers the journal
    // and advances `w2` cleanly to `m1`, proving the journal was genuinely recoverable.
    let fresh = lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(fresh.code, 0, "out={} err={}", fresh.out, fresh.err);
    assert_eq!(brought(&fresh.json), ["w2"], "{}", fresh.out);
    assert!(!w2_gd.join("aigit-apply.json").exists());
    assert_eq!(head(&lab, &w2), m1);
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
}

#[test]
fn worktree_replaced_after_scan_by_new_id_or_plain_dir_keeps_new_scene_and_updates_sibling() {
    // Part A: replaced by a new tracked worktree with a different `aigit-dir-id`.
    let lab = Lab::new("f1-replace-new-id");
    let repo = lab.repo();
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");
    let m0 = lab.main();
    let m1 = advance_main_via_repo(&lab, &[&w2, &w3], "from_main.txt", "main-1\n", "two");

    let gate = lab.root.join("gate-replace-id");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("spread_before_open={}", gate.display());

    std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                    ("AIGIT_NO_RUNNER", "1"),
                ],
                None,
            )
        });
        let _release = ReleaseGate(&gate);
        lab.wait_until("spread pauses after scan before opening targets", || {
            gate.join("reached").exists() || running.is_finished()
        });
        assert!(gate.join("reached").exists());

        // Remove old `w2` and recreate a brand-new worktree at the same path/gitdir with a new ID.
        lab.git(
            &repo,
            &["worktree", "remove", "--force", w2.to_str().unwrap()],
        );
        lab.git(&repo, &["branch", "-D", "aigit/w2"]);
        lab.git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "aigit/w2",
                w2.to_str().unwrap(),
                &m0,
            ],
        );
        let new_gd = gitdir_of(&lab, &w2);
        fs::write(new_gd.join("aigit-dir-id"), "brand-new-dir-id\n").unwrap();
        lab.write(&w2, "keep.txt", "new-dir-work\n");
        plant_recoverable_journal(
            &lab,
            &w2,
            &new_gd,
            "refs/heads/aigit/w2",
            &m0,
            &m1,
            "from_main.txt",
            "main-1\n",
        );

        drop(_release);
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "out={} err={}", r.out, r.err);
        assert!(r.err.trim().is_empty(), "unexpected stderr: {}", r.err);
        assert_eq!(brought(&r.json), ["w3"], "{}", r.out);
    });

    let new_gd = gitdir_of(&lab, &w2);
    assert!(new_gd.join("aigit-apply.json").is_file());
    assert_eq!(head(&lab, &w2), m0);
    assert_eq!(lab.read(&w2, "keep.txt"), "new-dir-work\n");
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
    assert!(lab.quiet(&w2, &["status"])["catch_up_error"].is_null());
    // Healthy sibling still progressed in the same pass.
    assert_eq!(head(&lab, &w3), m1);
    assert_eq!(lab.line(&w3, "f.txt", 2), "two");

    // Part B: replaced by a plain untracked worktree (must not be touched or locked).
    let lab2 = Lab::new("f1-replace-plain");
    let repo2 = lab2.repo();
    let p2 = lab2.connect("w2");
    let p3 = lab2.connect("w3");
    let b0 = lab2.main();
    let b1 = advance_main_via_repo(&lab2, &[&p2, &p3], "from_main.txt", "main-1\n", "two");

    let gate2 = lab2.root.join("gate-replace-plain");
    fs::create_dir_all(&gate2).unwrap();
    let pause2 = format!("spread_before_open={}", gate2.display());

    std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab2.run(
                &repo2,
                &["queue", "run"],
                &[
                    ("AIGIT_TEST_PAUSE", pause2.as_str()),
                    ("AIGIT_NO_RUNNER", "1"),
                ],
                None,
            )
        });
        let _release = ReleaseGate(&gate2);
        lab2.wait_until("spread pauses after scan before plain replacement", || {
            gate2.join("reached").exists() || running.is_finished()
        });
        assert!(gate2.join("reached").exists());

        lab2.git(
            &repo2,
            &["worktree", "remove", "--force", p2.to_str().unwrap()],
        );
        lab2.git(
            &repo2,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                p2.to_str().unwrap(),
                &b0,
            ],
        );
        lab2.write(&p2, "plain.txt", "untouched\n");

        drop(_release);
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "out={} err={}", r.out, r.err);
        assert!(r.err.trim().is_empty(), "unexpected stderr: {}", r.err);
        assert_eq!(brought(&r.json), ["w3"], "{}", r.out);
    });

    let plain_gd = gitdir_of(&lab2, &p2);
    assert_eq!(head(&lab2, &p2), b0);
    assert_eq!(lab2.read(&p2, "plain.txt"), "untouched\n");
    assert_eq!(lab2.line(&p2, "f.txt", 2), "2");
    assert!(!plain_gd.join("aigit-dir-id").exists());
    assert!(!plain_gd.join("aigit-work.json").exists());
    assert!(!plain_gd.join("aigit-work.lock").exists());
    assert_eq!(head(&lab2, &p3), b1);
}

#[test]
fn worktree_moved_after_lock_preserves_moved_dir_and_decoy() {
    let lab = Lab::new("f1-move-after-lock");
    let repo = lab.repo();
    let w2 = lab.connect("w2");
    let w2_gd = gitdir_of(&lab, &w2);
    let moved = lab.root.join("w2-moved");
    let m0 = lab.main();
    let m1 = advance_main_via_repo(&lab, &[&w2], "from_main.txt", "main-1\n", "two");

    plant_recoverable_journal(
        &lab,
        &w2,
        &w2_gd,
        "refs/heads/aigit/w2",
        &m0,
        &m1,
        "from_main.txt",
        "main-1\n",
    );

    let gate = lab.root.join("gate-move");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("open_if_free_after_lock={}", gate.display());

    std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                    ("AIGIT_NO_RUNNER", "1"),
                ],
                None,
            )
        });
        let _release = ReleaseGate(&gate);
        lab.wait_until("spread holds w2 lock before move", || {
            gate.join("reached").exists() || running.is_finished()
        });
        assert!(gate.join("reached").exists());

        // Move the worktree while keeping the same gitdir and `aigit-dir-id`,
        // then put an unrelated decoy directory at the old path.
        lab.git(
            &repo,
            &[
                "worktree",
                "move",
                w2.to_str().unwrap(),
                moved.to_str().unwrap(),
            ],
        );
        fs::create_dir_all(&w2).unwrap();
        fs::write(w2.join("decoy.txt"), "do-not-touch\n").unwrap();

        drop(_release);
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "out={} err={}", r.out, r.err);
        assert!(r.err.trim().is_empty(), "unexpected stderr: {}", r.err);
        assert_eq!(brought(&r.json), [""; 0], "{}", r.out);
    });

    assert_eq!(
        fs::read_to_string(w2.join("decoy.txt")).unwrap(),
        "do-not-touch\n"
    );
    assert!(!w2.join("from_main.txt").exists());
    assert!(w2_gd.join("aigit-apply.json").is_file());
    assert_eq!(head(&lab, &moved), m0);
    assert_eq!(lab.line(&moved, "f.txt", 2), "2");
    assert!(lab.quiet(&moved, &["status"])["catch_up_error"].is_null());

    // Subsequent explicit `sync` at the new location recovers and catches up cleanly.
    let synced = lab.quiet(&moved, &["sync"]);
    assert_eq!(synced["behind"], false, "{synced}");
    assert_eq!(head(&lab, &moved), m1);
    assert_eq!(lab.line(&moved, "f.txt", 2), "two");
}

#[test]
fn legacy_tracked_dir_follows_without_forcing_id_and_rejects_id_or_plain_replacement() {
    let lab = Lab::new("f1-legacy");
    let repo = lab.repo();
    let legacy = lab.connect("legacy");
    let legacy_gd = gitdir_of(&lab, &legacy);

    // Simulate pre-0.4 legacy directory: has `aigit-work.json`, no `aigit-dir-id`.
    fs::remove_file(legacy_gd.join("aigit-dir-id")).unwrap();
    assert!(legacy_gd.join("aigit-work.json").is_file());
    assert!(!legacy_gd.join("aigit-dir-id").exists());

    // Normal spread catches legacy directory up WITHOUT creating `aigit-dir-id`.
    let m1 = advance_main_via_repo(&lab, &[&legacy], "step1.txt", "one\n", "two");
    let r1 = lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r1.code, 0, "out={} err={}", r1.out, r1.err);
    assert_eq!(brought(&r1.json), ["legacy"], "{}", r1.out);
    assert_eq!(head(&lab, &legacy), m1);
    assert_eq!(lab.read(&legacy, "step1.txt"), "one\n");
    assert!(
        !legacy_gd.join("aigit-dir-id").exists(),
        "spread must not force legacy directory to assign aigit-dir-id"
    );

    // If a new `aigit-dir-id` appears after lock on a scanned legacy dir,
    // treat as identity change and preserve scene without recovering.
    let m2 = advance_main_via_repo(&lab, &[&legacy], "step2.txt", "two\n", "three");
    plant_recoverable_journal(
        &lab,
        &legacy,
        &legacy_gd,
        "refs/heads/aigit/legacy",
        &m1,
        &m2,
        "step2.txt",
        "two\n",
    );
    let gate = lab.root.join("gate-legacy-upgrade");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("open_if_free_after_lock={}", gate.display());

    std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                    ("AIGIT_NO_RUNNER", "1"),
                ],
                None,
            )
        });
        let _release = ReleaseGate(&gate);
        lab.wait_until("spread locks legacy dir before identity recheck", || {
            gate.join("reached").exists() || running.is_finished()
        });
        assert!(gate.join("reached").exists());

        fs::write(legacy_gd.join("aigit-dir-id"), "new-id-replaced-legacy\n").unwrap();

        drop(_release);
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "out={} err={}", r.out, r.err);
        assert_eq!(brought(&r.json), [""; 0], "{}", r.out);
    });

    assert!(legacy_gd.join("aigit-apply.json").is_file());
    assert_eq!(head(&lab, &legacy), m1);
    assert_eq!(lab.line(&legacy, "f.txt", 2), "two");
}
