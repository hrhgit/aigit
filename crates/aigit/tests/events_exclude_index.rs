//! Indexed `events` queries excluding `main_advanced` (W21).
mod common;
use common::*;
use rusqlite::Connection;
use serde_json::json;

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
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
