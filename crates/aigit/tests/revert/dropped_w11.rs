//! W11 regression tests for dropped landings: read-only commands, unified
//! carrier count, and event-seq-based `told_dropped`.
use crate::common::Lab;
use serde_json::Value;
use std::path::PathBuf;

fn landed_and_taken_in(lab: &Lab) -> (PathBuf, PathBuf, String, String) {
    let before = lab.main();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "two");
    let r = lab.ok(&w1, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    lab.settle();
    lab.set_line(&w2, "f.txt", 8, "eight");
    lab.quiet(&w2, &["sync"]);
    let change = lab.change(&w2);
    (w1, w2, change, before)
}

fn dropped_events(lab: &Lab) -> Vec<Value> {
    lab.events()
        .into_iter()
        .filter(|e| e["kind"] == "landings_dropped")
        .collect()
}

fn count_dropped(lab: &Lab) -> i64 {
    rusqlite::Connection::open(lab.data().join("state.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM dropped", [], |r| r.get(0))
        .unwrap()
}

fn meta_val(lab: &Lab, key: &str) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let mut stmt = db.prepare("SELECT value FROM meta WHERE key=?1").unwrap();
    let mut rows = stmt.query([key]).unwrap();
    rows.next().unwrap().map(|r| r.get(0).unwrap())
}

// W11.1: 只读命令（op: main、status、ls）不触发延后的 dropped 清理、不写库；写路径才清理。
#[test]
fn readonly_commands_do_not_prune_deferred_dropped_but_write_paths_do() {
    let lab = Lab::new("w11-ro-dropped");
    let before = lab.main();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.write(&w1, "d.txt", "val\n");
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    lab.settle();

    let repo = lab.repo();
    lab.git(&repo, &["reset", "-q", "--hard", &before]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(count_dropped(&lab), 1);

    // Restore content on `refs/aigit/main` and record under held-lock deferral.
    lab.write(&repo, "d.txt", "val\n");
    lab.git(&repo, &["add", "d.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "restore d"]);
    let restored = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["update-ref", "refs/aigit/main", &restored]);
    let main_req = serde_json::json!({"op": "main"}).to_string();
    let held = lab.run(
        &repo,
        &["request"],
        &[("AIGIT_TEST_HELD", "1"), ("AIGIT_NO_RUNNER", "1")],
        Some(&main_req),
    );
    assert_eq!(held.code, 0, "{} {}", held.out, held.err);
    assert_eq!(count_dropped(&lab), 1);
    assert!(meta_val(&lab, "dropped_check").is_some());

    // Read-only commands must NOT prune `dropped` or clear `dropped_check`.
    let r = lab.run(
        &repo,
        &["request"],
        &[("AIGIT_NO_RUNNER", "1")],
        Some(&main_req),
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(count_dropped(&lab), 1, "op: main must not prune dropped");
    assert!(meta_val(&lab, "dropped_check").is_some());

    let r = lab.run(&repo, &["ls"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(count_dropped(&lab), 1, "aigit ls must not prune dropped");

    let r = lab.run(
        &w2,
        &["status", "--no-plugins"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(
        count_dropped(&lab),
        1,
        "aigit status must not prune dropped"
    );
    assert!(meta_val(&lab, "dropped_check").is_some());

    // A write path (publish) runs `reconcile_for_write` and prunes the deferred row.
    lab.write(&w2, "note.txt", "hi\n");
    let r = lab.run(&w2, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(count_dropped(&lab), 0, "write path must prune dropped");
    assert!(meta_val(&lab, "dropped_check").is_none());
}

// W11.3: 钩子和后备提示统一用内核口径（open 改动），不计入已关闭改动的目录，也计入无本机目录的远端改动。
#[test]
fn carriers_count_matches_kernel_definition_for_closed_local_and_remote_open() {
    let lab = Lab::new("w11-carriers-def");
    let (_w1, _w2, _change, before) = landed_and_taken_in(&lab);
    let landing = lab.main();
    let repo = lab.repo();

    // Publish an open remote change (no local worktree) based on `landing`.
    let tree = lab.git(&repo, &["rev-parse", &format!("{landing}^{{tree}}")]);
    let remote_change = "aa11bb22cc33dd44ee55ff6600112233";
    let remote_ver = lab.git(
        &repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &landing,
            "-m",
            &format!("remote\n\nAigit-Change: {remote_change}\n"),
        ],
    );
    let pub_r = lab.request(serde_json::json!({
        "op": "publish", "change": remote_change, "commit": remote_ver, "title": "remote"
    }));
    assert_eq!(pub_r.code, 0, "{}", pub_r.out);

    // Open changes carrying `landing`: w2 + remote_change = 2 (closed w1 is NOT counted).
    // Close w2's change so ONLY the remote open change remains (1 open carrier, 2 local worktrees).
    let w2_change = lab.change(&lab.root.join("w2"));
    let close_r = lab.request(serde_json::json!({"op": "close", "change": w2_change}));
    assert_eq!(close_r.code, 0, "{}", close_r.out);

    let said = lab.git_said(&repo, &["reset", "--hard", &before]);
    assert!(
        said.contains("有 1 个别的目录已经并过这些内容"),
        "hook must use kernel open-carrier count (1 remote open, not 2 local worktrees): {said}"
    );
    let r = lab.run(&repo, &["ls"], &[], None);
    assert!(!r.err.contains("丢下了"), "{}", r.err);
    let evs = dropped_events(&lab);
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0]["data"]["carriers"].as_array().unwrap().len(), 1);
}

// W11.4: told_dropped 按 landings_dropped 事件序号记录；退回 M0 再前进到 M2、无钩子再次退回同一个 M0 时必须再提醒。
#[test]
fn told_dropped_uses_event_seq_and_warns_again_on_second_reset_to_same_commit() {
    let lab = Lab::new("w11-told-seq");
    let before = lab.main();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "first");
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    lab.settle();

    // First reset M1 -> M0 (with hook).
    let repo = lab.repo();
    let said = lab.git_said(&repo, &["reset", "--hard", &before]);
    assert!(said.contains("丢下了 1 次落地"), "{said}");
    let r = lab.run(&repo, &["ls"], &[], None);
    assert!(!r.err.contains("丢下了"), "hook already told: {}", r.err);
    let evs = dropped_events(&lab);
    assert_eq!(evs.len(), 1);
    let seq1 = evs[0]["seq"].as_i64().unwrap();
    assert_eq!(
        meta_val(&lab, "told_dropped").as_deref(),
        Some(seq1.to_string().as_str()),
        "told_dropped must store event seq, not commit SHA"
    );

    // Advance main again to M2 with a fresh landing from w2.
    let w2 = lab.connect("w2");
    lab.set_line(&w2, "f.txt", 4, "second");
    assert_eq!(lab.ok(&w2, &["land"])["entry"]["state"], "landed");
    lab.settle();

    // Remove the hook and reset M2 -> the EXACT SAME M0.
    std::fs::remove_file(repo.join(".git/hooks/reference-transaction")).unwrap();
    let said = lab.git_said(&repo, &["reset", "--hard", &before]);
    assert!(!said.contains("丢下了"), "{said}");

    // Next command must warn again because this is a new landings_dropped event!
    let r = lab.run(&repo, &["ls"], &[], None);
    assert!(
        r.err.contains("丢下了 1 次落地"),
        "second reset to same commit M0 must warn again: {}",
        r.err
    );
    let evs = dropped_events(&lab);
    assert_eq!(evs.len(), 2);
    let seq2 = evs[1]["seq"].as_i64().unwrap();
    assert_ne!(seq1, seq2);
    assert_eq!(
        meta_val(&lab, "told_dropped").as_deref(),
        Some(seq2.to_string().as_str())
    );
}
