//! Main-checkout alignment with `branch_seen` / `branch_note` and avoiding
//! spurious `branch_apart` alarms when landing from the main checkout (review #3).
mod common;

use common::{Lab, landed};

fn branch_seen(lab: &Lab) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.query_row(
        "SELECT value FROM meta WHERE key='branch_seen:main'",
        [],
        |r| r.get(0),
    )
    .ok()
}

fn branch_note(lab: &Lab) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.query_row("SELECT value FROM meta WHERE key='branch_note'", [], |r| {
        r.get::<_, String>(0)
    })
    .ok()
    .filter(|s| !s.is_empty())
}

// #3A: 主检出 `land` / `sync` / `abandon` 推进 `refs/heads/main` 时必须更新 `branch_seen:main`
// 并清空 `branch_note`，否则之后的 `git reset --hard` 会被下次只读 `status` 静默快进撤销。
#[test]
fn main_checkout_finalize_updates_branch_seen_so_git_reset_is_not_undone() {
    let lab = Lab::new("main-co-reset");
    let repo = lab.repo();
    let m0 = lab.main();

    lab.set_line(&repo, "f.txt", 2, "v1");
    let r = lab.ok(&repo, &["land"]);
    assert!(landed(&r), "{r}");
    let m1 = lab.main();
    assert_ne!(m1, m0);
    assert_eq!(lab.branch_main(), m1);
    assert_eq!(
        branch_seen(&lab).as_deref(),
        Some(m1.as_str()),
        "finalize in main checkout must update branch_seen:main immediately"
    );
    assert_eq!(branch_note(&lab), None);

    // User resets main back to m0 with plain git immediately after land.
    lab.git(&repo, &["reset", "-q", "--hard", &m0]);
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");

    // Next read-only status must treat this as a git reset (rewriting main to m0),
    // NOT fast-forward main back to m1 and overwrite working tree files.
    let st = lab.ok(&repo, &["status", "--no-plugins"]);
    assert_eq!(
        lab.branch_main(),
        m0,
        "status must not undo git reset --hard: {st}"
    );
    assert_eq!(lab.main(), m0, "main must follow the git reset: {st}");
    assert_eq!(
        lab.line(&repo, "f.txt", 2),
        "2",
        "working tree must not be overwritten back to v1: {st}"
    );
}

// #3A (abandon): 主检出在分支落后状态下 `aigit abandon` 将 `refs/heads/main` 推到主干后，
// 同样更新 `branch_seen:main` 并清掉 `branch_note`。
#[test]
fn main_checkout_abandon_updates_branch_seen_and_clears_branch_note() {
    let lab = Lab::new("main-co-abandon");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();

    // Block main checkout with conflicting edit while w1 lands.
    lab.set_line(&repo, "f.txt", 5, "local five");
    lab.set_line(&w1, "f.txt", 5, "landed five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let m1 = lab.main();
    assert_eq!(lab.branch_main(), m0);
    assert!(branch_note(&lab).is_some(), "blocked note should exist");

    // Abandoning in main checkout moves refs/heads/main to m1.
    lab.ok(&repo, &["abandon"]);
    assert_eq!(lab.branch_main(), m1);
    assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));
    assert_eq!(branch_note(&lab), None);

    // Subsequent git reset --hard m0 is respected rather than undone.
    lab.git(&repo, &["reset", "-q", "--hard", &m0]);
    lab.ok(&repo, &["status", "--no-plugins"]);
    assert_eq!(lab.branch_main(), m0);
    assert_eq!(lab.main(), m0);
}

// #3B: 主检出 `land --no-wait` 后 `queue run` 落地并跟上主干，不得产生虚假 `branch_apart (blocked)` 警报，
// 同时 `branch_seen:main` 更新、`branch_note` 清空、改动自动关闭。
#[test]
fn main_checkout_land_no_wait_then_queue_run_emits_no_spurious_branch_apart() {
    let lab = Lab::new("main-co-nowait");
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
        "M8: queue run `brought` must include enlisted main checkout: {run}"
    );
    let m1 = lab.main();
    assert_ne!(m1, m0);
    assert_eq!(lab.branch_main(), m1);
    assert_eq!(lab.line(&repo, "f.txt", 2), "v1");
    assert_eq!(lab.status(&repo), "");

    assert_eq!(
        lab.count("branch_apart", None),
        0,
        "must not emit spurious branch_apart event on main checkout land --no-wait"
    );
    assert_eq!(branch_seen(&lab).as_deref(), Some(m1.as_str()));
    assert_eq!(branch_note(&lab), None);

    let open = lab.ok(&repo, &["ls"])["changes"].as_array().unwrap().len();
    assert_eq!(open, 0, "landed change in main checkout must auto-close");
    let st = lab.ok(&repo, &["status", "--no-plugins"]);
    assert_eq!(st["last_landed"]["change"], change.as_str(), "{st}");
    assert_eq!(st["mirror"]["state"], "level", "{st}");
}

// #10: 主检出里打开改动后撤回本地修改，另一目录落地新文件、`queue run` 先经 `mirror::follow`
// 将主检出快进到新主干后，`catch_up` 仍须自动关掉这个已经和主干一致的空改动。
#[test]
fn main_checkout_reverted_edit_auto_closes_after_follow_fast_forwards() {
    let lab = Lab::new("main-co-reverted-empty");
    let repo = lab.repo();
    let w2 = lab.connect("w2");

    // Open a change in the main checkout, then revert its local edit with plain git.
    lab.set_line(&repo, "f.txt", 2, "temp");
    lab.quiet(&repo, &["publish"]);
    let c1 = lab.change(&repo);
    lab.git(&repo, &["checkout", "-q", "--", "f.txt"]);

    // Land an unrelated change from w2 via `queue run`.
    lab.write(&w2, "other.txt", "other\n");
    lab.quiet(&w2, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    assert_eq!(lab.branch_main(), lab.main());
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(
        shown["change"]["state"], "closed",
        "empty change in main checkout must auto-close even when follow fast-forwarded first: {shown}"
    );
    assert_eq!(shown["change"]["close_reason"], "empty", "{shown}");
    let open = lab.ok(&repo, &["ls"])["changes"].as_array().unwrap().len();
    assert_eq!(open, 0);
}

// #12: 外部直接推进 `refs/aigit/main`（模拟 `aigit-upstream` `down::follow_main` 或手工 `update-ref`）
// 后调用 `aigit request '{"op":"main"}'`，`mirror::align` 必须登记并触发 `spread`，
// 让空闲工作目录跟上主干并经 `#30` 自动关掉已落地改动。
#[test]
fn external_main_advance_triggers_spread_and_auto_closes_landed_change() {
    let lab = Lab::new("external-main-spread");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "from-upstream");
    let pub_r = lab.quiet(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    let version = pub_r["published"].as_str().unwrap().to_string();
    let tree = lab.git(&repo, &["rev-parse", &format!("{version}^{{tree}}")]);
    let msg = format!("upstream landing\n\nAigit-Change: {c1}\nAigit-Version: {version}\n");
    let m1 = lab.git(&repo, &["commit-tree", &tree, "-p", &m0, "-m", &msg]);
    lab.git(&repo, &["update-ref", common::MAIN, &m1, &m0]);

    // Invoke `aigit request '{"op":"main"}'` WITHOUT `AIGIT_NO_RUNNER`, just like aigit-upstream.
    let r = lab.run(&repo, &["request"], &[], Some(r#"{"op":"main"}"#));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);

    lab.wait_until(
        "idle workdirs to catch up to externally advanced main",
        || lab.git(&w1, &["rev-parse", "HEAD"]) == m1 && lab.git(&w2, &["rev-parse", "HEAD"]) == m1,
    );
    lab.settle();

    assert_eq!(lab.branch_main(), m1);
    assert_eq!(lab.line(&w2, "f.txt", 2), "from-upstream");
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(
        shown["change"]["state"], "closed",
        "landed change must auto-close after external main spread: {shown}"
    );
    assert_eq!(shown["change"]["close_reason"], "landed", "{shown}");
}

// #19a: `catch_up` 在 `apply` 与 `finalize` 之间如果 HEAD 被外部切走（`finalize` 放弃移 HEAD），
// 调 `end_if_done` 前必须复核 `base == main`，不能在目录仍停在旧基线时把改动误关掉。
#[test]
fn catch_up_does_not_close_change_when_head_switches_before_finalize() {
    let lab = Lab::new("catchup-head-switch");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();

    // Start w1 at a local commit on top of m0 so `merging.head` is that commit;
    // soft-resetting back to m0 before `finalize` makes `!is_ancestor(merging.head, HEAD)`.
    lab.git(&w1, &["commit", "-q", "--allow-empty", "-m", "w1-local"]);
    let w1_head = lab.git(&w1, &["rev-parse", "HEAD"]);
    assert_ne!(w1_head, m0);

    lab.set_line(&w1, "f.txt", 2, "two");
    let queued = lab.quiet(&w1, &["land", "--no-wait"]);
    let c1 = queued["entry"]["change"].as_str().unwrap().to_string();

    let gate = lab.root.join("catchup-gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("catch_up_before_finalize={}", gate.display());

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
        lab.wait_until("catch_up paused before finalize", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(gate.join("reached").exists(), "pause point must be reached");

        // Move w1's HEAD back to m0 (not a descendant of `merging.head == w1_head`),
        // without touching files (soft reset), so `finalize` clears `merging` and leaves HEAD at m0.
        lab.git(&w1, &["reset", "-q", "--soft", &m0]);

        std::fs::write(gate.join("go"), "").unwrap();
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });

    assert_eq!(
        lab.git(&w1, &["rev-parse", "HEAD"]),
        m0,
        "HEAD must stay at m0 after finalize aborted"
    );
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(
        shown["change"]["state"], "open",
        "catch_up must not close change when base != main after finalize: {shown}"
    );
}
