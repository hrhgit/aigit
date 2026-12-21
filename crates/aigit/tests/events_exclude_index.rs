//! Indexed `events` queries excluding `main_advanced` (W21).
mod common;
#[path = "kernel_events/native.rs"]
mod storage;
use common::*;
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

    let before_seq = storage::durable(&lab);
    let mut events = Vec::with_capacity(5002);
    for _ in 0..2500 {
        events.push(("main_advanced".to_owned(), None, "{}".to_owned()));
    }
    events.push((
        "conflict_found".to_owned(),
        Some(change.clone()),
        r#"{"paths":["f.txt"]}"#.to_owned(),
    ));
    for _ in 0..2500 {
        events.push(("main_advanced".to_owned(), None, "{}".to_owned()));
    }
    events.push((
        "dir_connected".to_owned(),
        None,
        r#"{"dir":"/tmp/x"}"#.to_owned(),
    ));
    let last_seq = *storage::append_many(&lab, &events, true).last().unwrap();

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
