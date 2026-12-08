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
