//! Regression tests for kernel consolidation (Sections 1–5):
//! 1. Unified top-level / `with` / `expect` parameter rejection across all 12 ops.
//! 2. Unified opening reconcile, `op: "queue"` pass + busy-lock skip, `merge` key parity,
//!    stranded `stale` catch-up, and runner progress without `nudge_pass`.
//! 3. `changes` + `events` `last_event` monotonicity.
//! 4. Unified `canceled` event + `candidate=NULL` + active-only landing settlement.
//! 5. Single-point fixes: missing `last_main` / `merge_rules`, `rollback` first-parent check,
//!    external landing `main`/`who`, `by: "pre-land"` in detail/events, trailer parsing parity.

#[path = "../common/mod.rs"]
mod common;
mod single_points;
mod small_fixes;

use common::{Lab, MAIN};
use rusqlite::Connection;
use serde_json::{Value, json};

pub(crate) fn open_db(lab: &Lab) -> Connection {
    Connection::open(lab.data().join("state.db")).unwrap()
}

pub(crate) fn commit_on(
    lab: &Lab,
    parents: &[&str],
    file: &str,
    content: &str,
    msg: &str,
) -> String {
    let repo = lab.repo();
    let p0 = parents[0];
    let tree = lab.git(&repo, &["rev-parse", &format!("{p0}^{{tree}}")]);
    let idx = lab.root.join(format!("idx-{}", std::process::id()));
    let _ = std::fs::remove_file(&idx);
    let idx_s = idx.to_string_lossy().into_owned();
    let run = |args: &[&str], stdin: Option<&str>| -> String {
        let mut cmd = std::process::Command::new("git");
        cmd.args(args)
            .current_dir(&repo)
            .env("GIT_INDEX_FILE", &idx_s);
        if stdin.is_some() {
            cmd.stdin(std::process::Stdio::piped());
        }
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        if let Some(data) = stdin {
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(data.as_bytes())
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run(&["read-tree", &tree], None);
    let blob = run(&["hash-object", "-w", "--stdin"], Some(content));
    run(
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},{file}"),
        ],
        None,
    );
    let new_tree = run(&["write-tree"], None);
    let _ = std::fs::remove_file(&idx);
    let mut args = vec!["commit-tree", &new_tree];
    for p in parents {
        args.push("-p");
        args.push(p);
    }
    args.push("-m");
    args.push(msg);
    lab.git(&repo, &args)
}

#[test]
fn all_twelve_ops_reject_unknown_top_level_and_nested_params() {
    let lab = Lab::new("s1-param-table");
    let main = lab.main();
    let tree = lab.git(&lab.repo(), &["rev-parse", &format!("{main}^{{tree}}")]);
    let cases = [
        json!({"op": "main", "bogus_param": 1}),
        json!({"op": "changes", "open": true, "bogus_param": 1}),
        json!({"op": "events", "since": 0, "bogus_param": 1}),
        json!({"op": "queue", "bogus_param": 1}),
        json!({"op": "merge", "tree": tree, "base": tree, "bogus_param": 1}),
        json!({"op": "publish", "change": "0".repeat(32), "commit": main, "bogus_param": 1}),
        json!({"op": "close", "change": "0".repeat(32), "bogus_param": 1}),
        json!({"op": "enqueue", "change": "0".repeat(32), "version": main, "bogus_param": 1}),
        json!({"op": "cancel", "entry": 1, "bogus_param": 1}),
        json!({"op": "verdict", "by": "ci", "commit": main, "decision": "pass", "bogus_param": 1}),
        json!({"op": "advance", "commit": main, "bogus_param": 1}),
        json!({"op": "connect", "dir": "/tmp/x", "bogus_param": 1}),
    ];
    for req in cases {
        let r = lab.request(req.clone());
        assert_eq!(r.json["error"], "usage", "req={req} out={}", r.out);
        assert!(
            r.json["message"]
                .as_str()
                .unwrap_or("")
                .contains("bogus_param"),
            "must name unknown key for req={req}: {}",
            r.out
        );
    }
    // Read ops reject `expect`; write ops reject `on_disk`.
    for op in ["main", "changes", "events", "queue", "merge"] {
        let r = lab.request(json!({"op": op, "expect": {"x": 1}}));
        assert_eq!(
            r.json["error"], "usage",
            "read op {op} must reject expect: {}",
            r.out
        );
    }
    for req in [
        json!({"op": "publish", "change": "0".repeat(32), "commit": main, "on_disk": true}),
        json!({"op": "close", "change": "0".repeat(32), "on_disk": true}),
        json!({"op": "enqueue", "change": "0".repeat(32), "version": main, "on_disk": true}),
        json!({"op": "cancel", "entry": 1, "on_disk": true}),
        json!({"op": "verdict", "by": "ci", "commit": main, "decision": "pass", "on_disk": true}),
        json!({"op": "advance", "commit": main, "on_disk": true}),
        json!({"op": "connect", "dir": "/tmp/x", "on_disk": true}),
    ] {
        let r = lab.request(req.clone());
        assert_eq!(
            r.json["error"], "usage",
            "write op must reject on_disk ({req}): {}",
            r.out
        );
    }
    // Nested `changes.events` rejects unknown keys.
    let bad_ev = lab.request(json!({
        "op": "changes", "open": true, "events": {"since": 0, "bogus_ev": 1}
    }));
    assert_eq!(bad_ev.json["error"], "usage", "{}", bad_ev.out);
    assert!(
        bad_ev.json["message"]
            .as_str()
            .unwrap_or("")
            .contains("bogus_ev"),
        "{}",
        bad_ev.out
    );
}

#[test]
fn queue_list_reconciles_moved_main_and_runs_pass_unless_locked() {
    let lab = Lab::new("s2-queue-pass");
    lab.git(&lab.repo(), &["config", "--add", "aigit.preLand", "gate"]);
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "v1");
    let land = lab.quiet(&w, &["land", "--no-wait"]);
    let old_cand = land["entry"]["candidate"].as_str().unwrap().to_string();
    let old_main = lab.main();

    // 1. External commit moves `refs/aigit/main`; `{"op": "queue"}` (no `entry`) reconciles
    //    and rebuilds the active entry's candidate on the new main.
    let ext = commit_on(&lab, &[&old_main], "other.txt", "ext\n", "ext");
    lab.git(&lab.repo(), &["update-ref", MAIN, &ext, &old_main]);
    let q1 = lab.request(json!({"op": "queue"}));
    assert_eq!(q1.code, 0, "{}", q1.out);
    assert_eq!(q1.json["entries"][0]["main"], ext, "{}", q1.out);
    assert_ne!(q1.json["entries"][0]["candidate"], old_cand, "{}", q1.out);

    // 2. Remove required check; while `queue.lock` is held, `op: "queue"` skips pass and reads;
    //    once unlocked, `op: "queue"` runs pass and lands the entry immediately.
    lab.git(&lab.repo(), &["config", "--unset-all", "aigit.preLand"]);
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lab.data().join("queue.lock"))
        .unwrap();
    lock.lock().unwrap();
    let busy = lab.request(json!({"op": "queue"}));
    assert_eq!(busy.code, 0, "{}", busy.out);
    assert_eq!(
        busy.json["entries"].as_array().unwrap().len(),
        1,
        "{}",
        busy.out
    );
    drop(lock);

    let after = lab.request(json!({"op": "queue"}));
    assert_eq!(after.code, 0, "{}", after.out);
    assert_eq!(after.json["entries"], json!([]), "{}", after.out);
    assert_eq!(lab.main_line("f.txt", 2), "v1");
}

#[test]
fn merge_with_and_without_theirs_return_same_keys_and_reconcile_main() {
    let lab = Lab::new("s2-merge-keys");
    let m0 = lab.main();
    let ext = commit_on(&lab, &[&m0], "other.txt", "ext\n", "ext");
    lab.git(&lab.repo(), &["update-ref", MAIN, &ext, &m0]);
    let base_tree = lab.git(&lab.repo(), &["rev-parse", &format!("{m0}^{{tree}}")]);

    let with_theirs = lab.request(json!({
        "op": "merge", "tree": base_tree, "base": base_tree, "theirs": m0
    }));
    assert_eq!(with_theirs.code, 0, "{}", with_theirs.out);
    assert_eq!(
        with_theirs.json["main"], ext,
        "merge with theirs must reconcile main: {}",
        with_theirs.out
    );

    let without_theirs = lab.request(json!({
        "op": "merge", "tree": base_tree, "base": base_tree
    }));
    assert_eq!(without_theirs.code, 0, "{}", without_theirs.out);
    let keys = |v: &Value| -> Vec<String> {
        let mut ks: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        ks.sort();
        ks
    };
    assert_eq!(
        keys(&with_theirs.json),
        keys(&without_theirs.json),
        "merge must return identical key set with or without theirs"
    );
}

#[test]
fn stranded_stale_is_consumed_by_queue_and_close_writes() {
    let lab = Lab::new("s2-stale-catchup");
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.quiet(&w1, &["publish"]);
    lab.set_line(&w2, "f.txt", 2, "two");
    lab.quiet(&w2, &["publish"]);
    lab.set_line(&w3, "g.txt", 1, "three");
    lab.quiet(&w3, &["publish"]);
    let c3 = lab.change(&w3);

    // Simulate a crashed earlier refresh: wipe `conflicts` and leave `stale` mark behind.
    let db = open_db(&lab);
    db.execute("DELETE FROM conflicts", []).unwrap();
    db.execute("INSERT OR IGNORE INTO stale(change_id) VALUES('')", [])
        .unwrap();
    drop(db);

    // Closing an unrelated change (main didn't move, rules didn't change) must still catch up `stale`.
    let closed = lab.request(json!({"op": "close", "change": c3}));
    assert_eq!(closed.code, 0, "{}", closed.out);

    let db = open_db(&lab);
    let stale_left: i64 = db
        .query_row("SELECT COUNT(*) FROM stale", [], |r| r.get(0))
        .unwrap();
    let conflicts: i64 = db
        .query_row("SELECT COUNT(*) FROM conflicts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stale_left, 0, "close must consume stranded stale marks");
    assert!(
        conflicts > 0,
        "conflicts must be recomputed from stranded stale"
    );
}

#[test]
fn runner_without_nudge_progresses_multi_entry_rejected_and_all_pass() {
    let lab = Lab::new("s2-runner-progress");
    lab.hook(
        "body=$(cat)\n\
         if echo \"$body\" | grep -q '\"a.txt\"'; then echo '{\"decision\":\"deny\",\"reason\":\"nope\"}'; exit 0; fi\n\
         echo '{\"decision\":\"allow\"}'\n",
    );
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    lab.write(&w1, "a.txt", "a1\n");
    let e1 = lab.quiet(&w1, &["land", "--no-wait", "-m", "deny-me"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    lab.write(&w2, "b.txt", "b1\n");
    let e2 = lab.quiet(&w2, &["land", "--no-wait", "-m", "ok-2"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    lab.write(&w3, "c.txt", "c1\n");
    let e3 = lab.quiet(&w3, &["land", "--no-wait", "-m", "ok-3"])["entry"]["entry"]
        .as_i64()
        .unwrap();

    let run = lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(e1)["state"], "rejected", "{run}");
    assert_eq!(lab.entry(e2)["state"], "landed", "{run}");
    assert_eq!(lab.entry(e3)["state"], "landed", "{run}");

    // Also verify an all-passed entry (after removing a required check) lands on `queue run`.
    lab.git(&lab.repo(), &["config", "--add", "aigit.preLand", "gate"]);
    let w4 = lab.connect("w4");
    lab.write(&w4, "d.txt", "d1\n");
    let e4 = lab.quiet(&w4, &["land", "--no-wait"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    std::fs::remove_file(lab.data().join("hooks/pre-land")).unwrap();
    lab.git(&lab.repo(), &["config", "--unset-all", "aigit.preLand"]);
    let run2 = lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(e4)["state"], "landed", "{run2}");
}

#[test]
fn changes_with_events_keeps_last_event_not_less_than_opened_seq_or_next() {
    let lab = Lab::new("s3-last-event");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let pub_r = lab.quiet(&w, &["publish"]);
    let c1 = lab.change(&w);
    let opened = pub_r["status"]["change"]["opened_seq"].as_i64().unwrap();

    // Lower `events_durable` below `opened_seq` and ask `events.since = max_event`
    // (empty returned events) to reproduce A.2 #13.
    let db = open_db(&lab);
    let max_ev: i64 = db
        .query_row("SELECT MAX(seq) FROM events", [], |r| r.get(0))
        .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('events_durable', ?1)",
        [(opened - 1).max(0).to_string()],
    )
    .unwrap();
    drop(db);

    let r = lab.request(json!({
        "op": "changes", "ids": [c1], "events": {"since": max_ev}
    }));
    assert_eq!(r.code, 0, "{}", r.out);
    let last_event = r.json["last_event"].as_i64().unwrap();
    let next = r.json["next"].as_i64().unwrap();
    let item_opened = r.json["changes"][0]["opened_seq"].as_i64().unwrap();
    assert!(
        last_event >= item_opened && last_event >= next,
        "last_event ({last_event}) must be >= opened_seq ({item_opened}) and next ({next}): {}",
        r.out
    );
}
