//! `publish` idempotent replay (`requests.response`, `reconcile`, per-change
//! `stale`) and indexed `events` queries excluding `main_advanced` (W21).
mod common;
use common::*;
use rusqlite::Connection;
use serde_json::{Value, json};

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

#[test]
fn publish_replay_stores_only_added_reconciles_main_and_ignores_global_stale() {
    let lab = quiet_lab("publish-replay-w21");
    let start = lab.main();
    let change = "abcdef0123456789abcdef0123456789";
    let version = helper_version(&lab, change, &start, &start, "f.txt", "1\nv1\n3\n");
    let req_id = "pub-replay-minimal";
    let req = json!({
        "op": "publish", "change": change, "commit": version, "request_id": req_id,
    });
    let first = lab.request(req.clone());
    assert_eq!(first.code, 0, "{}", first.out);
    assert_eq!(first.json["added"], true, "{}", first.out);
    assert_eq!(first.json["main"], start, "{}", first.out);

    // `requests.response` only stores what replay needs (`{"added": true}`).
    let stored: String = Connection::open(lab.data().join("state.db"))
        .unwrap()
        .query_row("SELECT response FROM requests WHERE id=?1", [req_id], |r| {
            r.get(0)
        })
        .unwrap();
    let stored_val: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(stored_val, json!({"added": true}), "{stored}");

    // Advance `refs/aigit/main` externally; replaying the same `publish` must
    // reconcile main first and return the updated `main` and `behind: true`.
    let repo = lab.repo();
    lab.write(&repo, "ext.txt", "external\n");
    lab.git(&repo, &["add", "ext.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "external"]);
    let moved = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["update-ref", MAIN, &moved]);

    let replay = lab.request(req.clone());
    assert_eq!(replay.code, 0, "{}", replay.out);
    assert_eq!(replay.json["added"], true, "{}", replay.out);
    assert_eq!(replay.json["main"], moved, "replay must reconcile main");
    assert_eq!(replay.json["behind"], true, "{}", replay.out);

    // With only a global `stale('')` row (and `refresh.lock` held so `catch_up`
    // leaves it alone), replaying `publish` must NOT run `conflict::refresh(Some(change))`
    // because `change` itself is not marked stale.
    let db = Connection::open(lab.data().join("state.db")).unwrap();
    db.execute("INSERT INTO stale(change_id) VALUES('')", [])
        .unwrap();
    drop(db);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(lab.data().join("refresh.lock"))
        .unwrap();
    lock.lock().unwrap();
    let replay2 = lab.run(
        &lab.repo(),
        &["request"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_TEST_ERRORPOINT", "conflict_refresh"),
        ],
        Some(&req.to_string()),
    );
    drop(lock);
    assert_eq!(replay2.code, 0, "{}", replay2.out);
    assert!(
        !replay2.err.contains("没能重算冲突"),
        "global stale('') must not trigger single-change refresh on replay: {}",
        replay2.err
    );
}

#[test]
fn events_exclude_main_advanced_returns_exact_results_over_large_log() {
    let lab = quiet_lab("events-exclude-index");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "v1");
    lab.quiet(&w, &["sync"]);
    let change = lab.change(&w);

    let db = Connection::open(lab.data().join("state.db")).unwrap();
    let before_seq: i64 = db
        .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))
        .unwrap();
    {
        let tx = db.unchecked_transaction().unwrap();
        let mut stmt = tx
            .prepare("INSERT INTO events(time, kind, change_id, data) VALUES(1, ?1, ?2, ?3)")
            .unwrap();
        for _ in 0..2500 {
            stmt.execute(rusqlite::params!["main_advanced", None::<&str>, "{}"])
                .unwrap();
        }
        stmt.execute(rusqlite::params![
            "conflict_found",
            Some(change.as_str()),
            "{\"paths\":[\"f.txt\"]}"
        ])
        .unwrap();
        for _ in 0..2500 {
            stmt.execute(rusqlite::params!["main_advanced", None::<&str>, "{}"])
                .unwrap();
        }
        stmt.execute(rusqlite::params![
            "dir_connected",
            None::<&str>,
            "{\"dir\":\"/tmp/x\"}"
        ])
        .unwrap();
        drop(stmt);
        tx.commit().unwrap();
    }
    let last_seq: i64 = db
        .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))
        .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('events_durable', ?1)",
        [last_seq.to_string()],
    )
    .unwrap();
    drop(db);

    // Global query excluding `main_advanced` returns both non-main events and advances `next`.
    let global = lab.request(json!({
        "op": "events", "since": before_seq, "limit": 200,
        "exclude": ["main_advanced"]
    }));
    assert_eq!(global.code, 0, "{}", global.out);
    let kinds: Vec<&str> = global.json["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["conflict_found", "dir_connected"]);
    assert_eq!(global.json["next"], last_seq);

    // Per-change query excluding `main_advanced` and `dir_connected` returns only `conflict_found`.
    let per_change = lab.request(json!({
        "op": "events", "since": before_seq, "change": change, "limit": 200,
        "exclude": ["main_advanced", "dir_connected"]
    }));
    assert_eq!(per_change.code, 0, "{}", per_change.out);
    let kinds2: Vec<&str> = per_change.json["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds2, vec!["conflict_found"]);
    assert_eq!(per_change.json["next"], last_seq);
}
