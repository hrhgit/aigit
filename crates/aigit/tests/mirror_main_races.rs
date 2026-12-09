//! Regression tests for main-checkout concurrency, atomic branch moves,
//! and spurious `branch_apart` alarms (S1, S4, M6, M7).
mod common;

use common::Lab;

fn branch_seen(lab: &Lab) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.query_row(
        "SELECT value FROM meta WHERE key='branch_seen:main'",
        [],
        |r| r.get(0),
    )
    .ok()
}

fn branch_apart_count(lab: &Lab) -> i64 {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.query_row(
        "SELECT COUNT(*) FROM events WHERE kind='branch_apart'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

// S1a: `follow` 的 `git merge --ff-only` 窗口内切到新分支 `topic` 且带脏修改，
// 不得把无关分支 `topic` 快进到新主干，也不得发虚假 `branch_apart`。
#[test]
fn s1_follow_ff_failure_does_not_fast_forward_switched_branch() {
    let lab = Lab::new("s1-switch");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.quiet(&repo, &["sync"]); // enlist main checkout
    let c1 = lab.main();

    lab.set_line(&repo, "f.txt", 2, "dirty-main");
    lab.set_line(&w1, "f.txt", 2, "w1-two");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let gate = lab.root.join("gate-switch");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("follow_merge={}", gate.display());
    std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("follow paused before merge", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.git(&repo, &["switch", "-q", "-c", "topic"]);
        std::fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_eq!(
        lab.git(&repo, &["rev-parse", "refs/heads/topic"]),
        c1,
        "S1a: unrelated branch `topic` must not be fast-forwarded"
    );
    assert_eq!(lab.branch_main(), c1);
    assert_eq!(branch_apart_count(&lab), 0);
}

// S1b: `follow` 的 `git merge --ff-only` 窗口内用户在 `main` 上做了新提交 `c2`，
// 不得擅自创建合并提交改写历史，也不得发虚假 `branch_apart`。
#[test]
fn s1_follow_ff_failure_does_not_create_merge_commit_over_user_commit() {
    let lab = Lab::new("s1-commit");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.git(&repo, &["config", "aigit.mainHook", "false"]);
    lab.quiet(&repo, &["sync"]);
    lab.set_line(&w1, "f.txt", 2, "w1-two");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let gate = lab.root.join("gate-commit");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("follow_merge={}", gate.display());
    let c2 = std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("follow paused before merge", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.set_line(&repo, "f.txt", 8, "c2-eight");
        lab.git(&repo, &["commit", "-q", "-am", "user c2"]);
        let c2 = lab.branch_main();
        std::fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        c2
    });
    assert_eq!(lab.branch_main(), c2);
    assert_eq!(
        lab.git(&repo, &["rev-list", "--parents", "-1", "refs/heads/main"])
            .split_whitespace()
            .count(),
        2,
        "S1b: refs/heads/main must remain single-parent commit c2"
    );
    assert_eq!(branch_apart_count(&lab), 0);
}

// S1c: `follow` 的 `git merge --ff-only` 窗口内用户在 `main` 上执行 `git reset m0`，
// 不得覆写工作区文件或把 `main` 快进回新主干。
#[test]
fn s1_follow_ff_failure_does_not_overwrite_mixed_reset() {
    let lab = Lab::new("s1-reset");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();
    lab.set_line(&repo, "f.txt", 7, "seven-c1");
    lab.git(&repo, &["commit", "-q", "-am", "c1"]);
    lab.quiet(&repo, &["sync"]);
    let c1 = lab.branch_main();
    assert_eq!(lab.main(), c1);

    lab.set_line(&w1, "f.txt", 2, "w1-two");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let gate = lab.root.join("gate-reset");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("follow_merge={}", gate.display());
    std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("follow paused before merge", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.git(&repo, &["reset", "-q", &m0]);
        std::fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_eq!(lab.branch_main(), m0);
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(lab.line(&repo, "f.txt", 7), "seven-c1");
    assert_eq!(branch_seen(&lab).as_deref(), Some(c1.as_str()));
    assert_eq!(branch_apart_count(&lab), 0);
}

// S4: `spread -> catch_up` 对已入册主检出必须核对 `branch_seen == HEAD` 并在 `branch.lock` 内校验，
// 并发 `git reset --hard` 绝不被静默快进撤销或覆写工作树。
#[test]
fn s4_spread_catch_up_respects_concurrent_git_reset_in_main_checkout() {
    let lab = Lab::new("s4-spread-reset");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.quiet(&repo, &["sync"]);
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "w1-v1");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let gate = lab.root.join("gate-spread");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("spread={}", gate.display());
    let m1 = std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("queue run reached spread", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(gate.join("reached").exists());
        let m1 = lab.main();
        assert_eq!(lab.branch_main(), m1);
        assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));

        lab.git(&repo, &["reset", "-q", "--hard", &m0]);
        assert_eq!(lab.line(&repo, "f.txt", 2), "2");

        std::fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        m1
    });

    assert_eq!(lab.branch_main(), m0);
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));

    let st = lab.ok(&repo, &["status", "--no-plugins"]);
    assert_eq!(lab.main(), m0, "{st}");
    assert_eq!(lab.branch_main(), m0, "{st}");
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
}

// M6a: 主检出 `hold` 期间自身改动落地，解除 `hold` 后普通命令即可无 `branch_apart` 跟上并关改动。
#[test]
fn m6_main_checkout_catches_up_after_hold_release_without_branch_apart() {
    let lab = Lab::new("m6-hold-release");
    let repo = lab.repo();
    lab.set_line(&repo, "f.txt", 2, "mine-hold");
    let queued = lab.quiet(&repo, &["land", "--no-wait"]);
    let c1 = queued["entry"]["change"].as_str().unwrap().to_string();
    lab.quiet(&repo, &["hold", "--key", "h", "--for", "600"]);
    lab.quiet(&repo, &["queue", "run"]);
    let m1 = lab.main();
    assert_ne!(lab.branch_main(), m1);
    assert_eq!(lab.count("branch_apart", None), 0);

    lab.quiet(&repo, &["hold", "--key", "h", "--release"]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.branch_main(), m1);
    assert_eq!(lab.count("branch_apart", None), 0);
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "landed", "{shown}");
}

// M6b/c: 外部推进主干与 runner 在 `after_main` 崩溃恢复时，非 `after_batch` 命令也能带主检出跟上，
// 不发虚假 `branch_apart (blocked)`。
#[test]
fn m6_external_advance_and_after_main_crash_emit_no_spurious_branch_apart() {
    // External advance (`update-ref` + `status`)
    {
        let lab = Lab::new("m6-external-advance");
        let repo = lab.repo();
        let m0 = lab.main();
        lab.set_line(&repo, "f.txt", 2, "mine-ext");
        let pub_r = lab.quiet(&repo, &["publish"]);
        let c1 = lab.change(&repo);
        let version = pub_r["published"].as_str().unwrap().to_string();
        let tree = lab.git(&repo, &["rev-parse", &format!("{version}^{{tree}}")]);
        let msg = format!("upstream\n\nAigit-Change: {c1}\nAigit-Version: {version}\n");
        let m1 = lab.git(&repo, &["commit-tree", &tree, "-p", &m0, "-m", &msg]);
        lab.git(&repo, &["update-ref", common::MAIN, &m1, &m0]);

        let st = lab.quiet(&repo, &["status", "--no-plugins"]);
        assert_eq!(lab.branch_main(), m1, "{st}");
        assert_eq!(lab.count("branch_apart", None), 0);
        let shown = lab.ok(&repo, &["show", &c1]);
        assert_eq!(shown["change"]["state"], "closed", "{shown}");
        assert_eq!(shown["change"]["close_reason"], "landed", "{shown}");
    }

    // Runner crash at `after_main`
    {
        let lab = Lab::new("m6-after-main-crash");
        let repo = lab.repo();
        lab.set_line(&repo, "f.txt", 2, "mine-crash");
        lab.quiet(&repo, &["land", "--no-wait"]);
        let died = lab.run(
            &repo,
            &["queue", "run"],
            &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "after_main")],
            None,
        );
        assert_eq!(died.code, 86, "{} {}", died.out, died.err);
        let m1 = lab.main();
        assert_ne!(lab.branch_main(), m1);

        let st = lab.quiet(&repo, &["status", "--no-plugins"]);
        assert_eq!(lab.branch_main(), m1, "{st}");
        assert_eq!(lab.count("branch_apart", None), 0);
    }
}

// M6d: `follow` 期间主检出自身改动已有新版本排进队列时，返回延后而非 `branch_apart (blocked)`。
#[test]
fn m6_queued_change_in_main_checkout_defers_without_branch_apart() {
    let lab = Lab::new("m6-queued-defers");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&repo, "f.txt", 2, "repo-v1");
    lab.quiet(&repo, &["publish"]);
    lab.set_line(&w1, "f.txt", 2, "repo-v1");
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let change = lab.change(&repo);
    let st = lab.quiet(&repo, &["show", &change]);
    let ver = st["version"]["commit"].as_str().unwrap().to_string();
    lab.git(&repo, &["config", "aigit.follow", "true"]);

    let gate = lab.root.join("gate-q");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("follow_merge={}", gate.display());
    std::thread::scope(|s| {
        let cmd = s.spawn(|| {
            lab.run(
                &repo,
                &["ls"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("follow paused before merge", || {
            gate.join("reached").exists() || cmd.is_finished()
        });
        assert!(gate.join("reached").exists());
        let req =
            serde_json::json!({"op": "enqueue", "change": change, "version": ver, "message": "v2"});
        let enq = lab.request(req);
        assert_eq!(enq.code, 0, "{} {}", enq.out, enq.err);
        std::fs::write(gate.join("go"), "").unwrap();
        let r = cmd.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_ne!(
        lab.branch_main(),
        lab.main(),
        "M6d: follow must defer while repo's change is queued"
    );
    assert_eq!(branch_apart_count(&lab), 0);

    // Once the queued entry is processed, main checkout catches up cleanly without branch_apart.
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(branch_apart_count(&lab), 0);
}

// M7: `finalize` 在 `branch.lock` 内经 `move_branch_ref` 原子移 ref 并更新 `branch_seen`，
// 在 `merge_head` 故障点崩溃后，无论是主干回退还是用户 `git reset --hard` 都保持一致且无假警报。
#[test]
fn m7_merge_head_failpoint_keeps_branch_seen_atomic() {
    // (a) Main rewound to m0 after `merge_head` crash: `ls` must NOT pull main back to m1.
    {
        let lab = Lab::new("m7-rewind-main");
        let repo = lab.repo();
        let w1 = lab.connect("w1");
        let m0 = lab.main();
        lab.git(&repo, &["config", "aigit.follow", "false"]);
        lab.set_line(&w1, "f.txt", 2, "w1-v1");
        lab.quiet(&w1, &["land", "--no-wait"]);
        lab.quiet(&repo, &["queue", "run"]);
        let m1 = lab.main();
        assert_ne!(m1, m0);

        let died = lab.run(
            &repo,
            &["sync"],
            &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_head")],
            None,
        );
        assert_eq!(died.code, 86, "{} {}", died.out, died.err);
        assert_eq!(lab.branch_main(), m1);
        assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));

        lab.git(&repo, &["update-ref", common::MAIN, &m0, &m1]);
        lab.quiet(&repo, &["ls"]);
        assert_eq!(lab.main(), m0);
    }

    // (b) `git reset --hard m0` after `merge_head` crash: `status` respects reset with 0 branch_apart.
    {
        let lab = Lab::new("m7-reset-branch");
        let repo = lab.repo();
        let w1 = lab.connect("w1");
        let m0 = lab.main();
        lab.git(&repo, &["config", "aigit.follow", "false"]);
        lab.set_line(&w1, "f.txt", 2, "w1-v1");
        lab.quiet(&w1, &["land", "--no-wait"]);
        lab.quiet(&repo, &["queue", "run"]);
        let m1 = lab.main();

        let died = lab.run(
            &repo,
            &["sync"],
            &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_head")],
            None,
        );
        assert_eq!(died.code, 86, "{} {}", died.out, died.err);
        assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));

        lab.git(&repo, &["config", "aigit.follow", "true"]);
        lab.git(&repo, &["reset", "-q", "--hard", &m0]);
        let st = lab.quiet(&repo, &["status", "--no-plugins"]);
        assert_eq!(lab.main(), m0, "{st}");
        assert_eq!(lab.branch_main(), m0, "{st}");
        assert_eq!(st["mirror"]["state"], "level", "{st}");
        assert_eq!(lab.count("branch_apart", None), 0);
    }
}
