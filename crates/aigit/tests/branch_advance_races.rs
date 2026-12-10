//! Concurrency and `branch_seen`/`branch_note` invariants for moving `aigit.main`
//! inside `branch.lock` (migrated from round-named `mirror_main_races.rs` and
//! `mirror_main_checkout.rs`).
mod common;

use common::{Lab, landed};

fn branch_seen(lab: &Lab) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).ok()?;
    db.query_row(
        "SELECT value FROM state WHERE key='branch_seen:main'",
        [],
        |r| r.get(0),
    )
    .ok()
}

fn branch_note(lab: &Lab) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).ok()?;
    db.query_row("SELECT value FROM state WHERE key='branch_note'", [], |r| {
        r.get::<_, String>(0)
    })
    .ok()
    .filter(|s| !s.is_empty())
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

// Main checkout `land` / `sync` updates `branch_seen:main` and clears `branch_note`;
// under forward-only main, a subsequent `git reset --hard` brings the branch back and warns once.
#[test]
fn main_checkout_finalize_updates_branch_seen_and_git_reset_brings_branch_back() {
    let lab = Lab::new("bar-co-reset");
    let repo = lab.repo();
    let m0 = lab.main();

    lab.set_line(&repo, "f.txt", 2, "v1");
    let r = lab.ok(&repo, &["land"]);
    assert!(landed(&r), "{r}");
    let m1 = lab.main();
    assert_ne!(m1, m0);
    assert_eq!(lab.branch_main(), m1);
    assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));
    assert_eq!(branch_note(&lab), None);

    lab.git(&repo, &["reset", "-q", "--hard", &m0]);
    let st = lab.run(&repo, &["status", "--no-plugins"], &[], None);
    assert_eq!(st.code, 0, "{} {}", st.out, st.err);
    assert!(st.err.contains("分支被退回或改写过"), "{}", st.err);
    assert_eq!(lab.main(), m1, "{}", st.out);
    assert_eq!(lab.branch_main(), m1, "{}", st.out);
    assert_eq!(lab.line(&repo, "f.txt", 2), "v1");
}

// Main checkout `abandon` updates `branch_seen:main` and clears `branch_note`.
#[test]
fn main_checkout_abandon_updates_branch_seen_and_clears_branch_note() {
    let lab = Lab::new("bar-co-abandon");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();

    lab.set_line(&repo, "f.txt", 5, "local five");
    lab.set_line(&w1, "f.txt", 5, "landed five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let m1 = lab.main();
    assert_eq!(lab.branch_main(), m0);
    assert!(branch_note(&lab).is_some());

    lab.ok(&repo, &["abandon"]);
    assert_eq!(lab.branch_main(), m1);
    assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));
    assert_eq!(branch_note(&lab), None);

    lab.git(&repo, &["reset", "-q", "--hard", &m0]);
    let st = lab.run(&repo, &["status", "--no-plugins"], &[], None);
    assert_eq!(st.code, 0, "{} {}", st.out, st.err);
    assert!(st.err.contains("分支被退回或改写过"), "{}", st.err);
    assert_eq!(lab.main(), m1);
    assert_eq!(lab.branch_main(), m1);
}

// Main checkout `land --no-wait` then `queue run` reports `brought`, emits 0 `branch_apart`,
// updates `branch_seen`, and auto-closes the change with `last_landed`.
#[test]
fn main_checkout_land_no_wait_then_queue_run_emits_no_spurious_branch_apart() {
    let lab = Lab::new("bar-co-nowait");
    lab.hook("cat > /dev/null; exit 0");
    let repo = lab.repo();
    let m0 = lab.main();

    lab.set_line(&repo, "f.txt", 2, "v1");
    let queued = lab.quiet(&repo, &["land", "--no-wait"]);
    let change = queued["entry"]["change"].as_str().unwrap().to_string();

    let run = lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(run["processed"], 1, "{run}");
    let brought: Vec<&str> = run["brought"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        brought.iter().any(|p| std::path::Path::new(p) == repo),
        "{run}"
    );
    let m1 = lab.main();
    assert_ne!(m1, m0);
    assert_eq!(lab.branch_main(), m1);
    assert_eq!(lab.line(&repo, "f.txt", 2), "v1");
    assert_eq!(lab.status(&repo), "");
    assert_eq!(lab.count("branch_apart", None), 0);
    assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));
    assert_eq!(branch_note(&lab), None);
    assert_eq!(
        lab.ok(&repo, &["ls"])["changes"].as_array().unwrap().len(),
        0
    );
    let st = lab.ok(&repo, &["status", "--no-plugins"]);
    assert_eq!(st["last_landed"]["change"], change.as_str(), "{st}");
    assert_eq!(st["mirror"]["state"], "level", "{st}");
}

// Dirty main checkout switching to `topic` during `follow_merge` neither fast-forwards
// `topic` nor emits spurious `branch_apart`.
#[test]
fn follow_failure_does_not_fast_forward_switched_branch() {
    let lab = Lab::new("bar-switch");
    lab.hook("cat > /dev/null; exit 0");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.quiet(&repo, &["sync"]);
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
        lab.wait_until("follow paused before read-tree", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.git(&repo, &["switch", "-q", "-c", "topic"]);
        std::fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_eq!(lab.git(&repo, &["rev-parse", "refs/heads/topic"]), c1);
    assert_eq!(lab.branch_main(), c1);
    assert_eq!(branch_apart_count(&lab), 0);
}

// Concurrent user commit on `main` during `follow_merge` is preserved with 0 `branch_apart`.
#[test]
fn follow_failure_does_not_create_merge_commit_over_user_commit() {
    let lab = Lab::new("bar-commit");
    lab.hook("cat > /dev/null; exit 0");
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
        lab.wait_until("follow paused before read-tree", || {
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
        2
    );
    assert_eq!(branch_apart_count(&lab), 0);
}

// Concurrent mixed `git reset m0` during `follow_merge` is preserved with 0 `branch_apart`.
#[test]
fn follow_failure_does_not_overwrite_mixed_reset() {
    let lab = Lab::new("bar-reset");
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
        lab.wait_until("follow paused before read-tree", || {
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

// `spread` catch-up on enlisted main checkout respects concurrent `git reset --hard`.
#[test]
fn spread_catch_up_respects_concurrent_git_reset_in_main_checkout() {
    let lab = Lab::new("bar-spread-reset");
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
        std::fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        m1
    });

    assert_eq!(lab.branch_main(), m0);
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));

    let st = lab.run(&repo, &["status", "--no-plugins"], &[], None);
    assert_eq!(st.code, 0, "{} {}", st.out, st.err);
    assert!(st.err.contains("分支被退回或改写过"), "{}", st.err);
    assert_eq!(lab.main(), m1, "{}", st.out);
    assert_eq!(lab.branch_main(), m1, "{}", st.out);
}

// Releasing `hold` on main checkout catches up cleanly without `branch_apart`.
#[test]
fn main_checkout_catches_up_after_hold_release_without_branch_apart() {
    let lab = Lab::new("bar-hold-release");
    let repo = lab.repo();
    lab.set_line(&repo, "f.txt", 2, "mine-hold");
    let queued = lab.quiet(&repo, &["land", "--no-wait"]);
    let c1 = queued["entry"]["change"].as_str().unwrap().to_string();
    lab.quiet(&repo, &["hold", "h", "--for", "600"]);
    lab.quiet(&repo, &["queue", "run"]);
    let m1 = lab.main();
    assert_ne!(lab.branch_main(), m1);
    assert_eq!(lab.count("branch_apart", None), 0);

    lab.quiet(&repo, &["hold", "--release", "h"]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.branch_main(), m1);
    assert_eq!(lab.count("branch_apart", None), 0);
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "landed", "{shown}");
}

// External advance and runner crash at `after_main` recover with 0 spurious `branch_apart`.
#[test]
fn external_advance_and_after_main_crash_emit_no_spurious_branch_apart() {
    let lab = Lab::new("bar-ext-advance");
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

    let lab2 = Lab::new("bar-after-main-crash");
    lab2.hook("cat > /dev/null; exit 0");
    let repo2 = lab2.repo();
    lab2.set_line(&repo2, "f.txt", 2, "mine-crash");
    lab2.quiet(&repo2, &["land", "--no-wait"]);
    let died = lab2.run(
        &repo2,
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "after_main")],
        None,
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    let m1_2 = lab2.main();
    assert_ne!(lab2.branch_main(), m1_2);

    let st2 = lab2.quiet(&repo2, &["status", "--no-plugins"]);
    assert_eq!(lab2.branch_main(), m1_2, "{st2}");
    assert_eq!(lab2.count("branch_apart", None), 0);
}

// Main checkout's own change becoming queued during `follow_merge` defers with 0 `branch_apart`.
#[test]
fn queued_change_in_main_checkout_defers_without_branch_apart() {
    let lab = Lab::new("bar-queued-defers");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&repo, "f.txt", 2, "repo-v1");
    lab.quiet(&repo, &["publish"]);
    lab.set_line(&w1, "f.txt", 8, "w1-eight");
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let change = lab.change(&repo);
    let ver = lab.quiet(&repo, &["show", &change])["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    lab.hook("cat > /dev/null; exit 0");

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
        lab.wait_until("follow paused before read-tree", || {
            gate.join("reached").exists() || cmd.is_finished()
        });
        assert!(gate.join("reached").exists());
        let enq = lab.request(serde_json::json!({
            "op": "enqueue", "change": change, "version": ver, "message": "v2"
        }));
        assert_eq!(enq.code, 0, "{}", enq.out);
        std::fs::write(gate.join("go"), "").unwrap();
        let r = cmd.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    assert_ne!(lab.branch_main(), lab.main());
    assert_eq!(branch_apart_count(&lab), 0);

    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(branch_apart_count(&lab), 0);
}

// `finalize` updates `branch_seen` inside `branch.lock` before `merge_head` failpoint,
// keeping both direct `refs/aigit/main` recovery and subsequent `git reset --hard` consistent.
#[test]
fn merge_head_failpoint_keeps_branch_seen_consistent() {
    let lab = Lab::new("bar-m7-rewrite");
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
    assert_eq!(lab.branch_main(), m1);
    assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));
    lab.git(&repo, &["update-ref", common::MAIN, &m0, &m1]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.main(), m0);

    let lab2 = Lab::new("bar-m7-reset");
    let repo2 = lab2.repo();
    let w2 = lab2.connect("w2");
    let base = lab2.main();
    lab2.git(&repo2, &["config", "aigit.follow", "false"]);
    lab2.set_line(&w2, "f.txt", 2, "w2-v1");
    lab2.quiet(&w2, &["land", "--no-wait"]);
    lab2.quiet(&repo2, &["queue", "run"]);
    let m1_2 = lab2.main();
    let died2 = lab2.run(
        &repo2,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_head")],
        None,
    );
    assert_eq!(died2.code, 86, "{} {}", died2.out, died2.err);
    assert_eq!(branch_seen(&lab2).as_deref(), Some(m1_2.as_str()));
    lab2.git(&repo2, &["config", "aigit.follow", "true"]);
    lab2.git(&repo2, &["reset", "-q", "--hard", &base]);
    let st = lab2.run(
        &repo2,
        &["status", "--no-plugins"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(st.code, 0, "{} {}", st.out, st.err);
    assert!(st.err.contains("分支被退回或改写过"), "{}", st.err);
    assert_eq!(lab2.main(), m1_2, "{}", st.out);
    assert_eq!(lab2.branch_main(), m1_2, "{}", st.out);
    assert_eq!(st.json["mirror"]["state"], "level", "{}", st.out);
    assert_eq!(lab2.count("branch_apart", None), 0);
}
