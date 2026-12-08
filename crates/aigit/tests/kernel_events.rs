//! Kernel event stream filtering and snapshot consistency (`publish::events`).
mod common;

use common::Lab;
use serde_json::json;

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

// 大量全仓 main_advanced 事件不会挤掉工作目录 status/sync 的 200 条事件窗口。
#[test]
fn events_exclude_prevents_main_advanced_starvation_in_report() {
    let lab = Lab::new("events-exclude");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "mine");
    lab.ok(&w, &["sync"]);
    let change = lab.change(&w);

    // Inject >210 durable main_advanced events followed by a change-specific event.
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let mut last_seq = 0i64;
    for i in 0..215 {
        db.execute(
            "INSERT INTO events(time, kind, change_id, data) VALUES(?1, 'main_advanced', NULL, ?2)",
            rusqlite::params![unix_now(), format!(r#"{{"to":"m{i}"}}"#)],
        )
        .unwrap();
        last_seq = db.last_insert_rowid();
    }
    db.execute(
        "INSERT INTO events(time, kind, change_id, data) VALUES(?1, 'conflict_found', ?2, ?3)",
        rusqlite::params![unix_now(), &change, r#"{"paths":["f.txt"],"with":null}"#],
    )
    .unwrap();
    let conflict_seq = db.last_insert_rowid();
    // Trailing main_advanced after conflict_found.
    db.execute(
        "INSERT INTO events(time, kind, change_id, data) VALUES(?1, 'main_advanced', NULL, ?2)",
        rusqlite::params![unix_now(), r#"{"to":"m_tail"}"#],
    )
    .unwrap();
    let tail_seq = db.last_insert_rowid();
    db.execute(
        "INSERT INTO meta(key, value) VALUES('events_durable', ?1) ON CONFLICT(key) DO UPDATE SET value=?1",
        [tail_seq.to_string()],
    )
    .unwrap();
    drop(db);
    assert!(conflict_seq > last_seq);

    // Read-only status still sees conflict_found despite 215 preceding main_advanced events.
    let st = lab.ok(&w, &["status"]);
    let evs = st["events"].as_array().unwrap();
    assert!(
        evs.iter()
            .any(|e| e["kind"] == "conflict_found" && e["seq"] == conflict_seq),
        "conflict_found must not be starved by main_advanced: {st}"
    );
    assert!(evs.iter().all(|e| e["kind"] != "main_advanced"));

    // Direct events request with exclude advances next past trailing excluded events.
    let direct = lab
        .request(json!({
            "op": "events",
            "since": 0,
            "change": change,
            "limit": 50,
            "exclude": ["main_advanced"],
        }))
        .json;
    assert_eq!(direct["next"], tail_seq, "{direct}");
}

// publish::events 带 exclude 在并发写入下共用同一读快照，游标 next 不会越过并发事件。
#[test]
fn events_exclude_uses_one_snapshot_and_does_not_skip_concurrent_events() {
    let lab = Lab::new("events-exclude-snap");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "mine");
    lab.quiet(&w, &["publish"]);
    let change = lab.change(&w);

    // Seed a trailing excluded event so query 2 advances `next` past it.
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute(
        "INSERT INTO events(time, kind, change_id, data) VALUES(?1, 'main_advanced', NULL, '{}')",
        [unix_now()],
    )
    .unwrap();
    let before_seq = db.last_insert_rowid();
    drop(db);

    let gate = lab.root.join("events-snap-gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("events_exclude_after_select={}", gate.display());
    let req = json!({
        "op": "events",
        "since": 0,
        "change": change,
        "limit": 50,
        "exclude": ["main_advanced"],
    })
    .to_string();

    let (first_res, concurrent_seq) = std::thread::scope(|s| {
        let reader = s.spawn(|| {
            lab.run(
                &lab.repo(),
                &["request"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                Some(&req),
            )
        });
        lab.wait_until("reader paused between selects", || {
            gate.join("reached").exists() || reader.is_finished()
        });
        assert!(gate.join("reached").exists(), "pause point must be hit");

        // Another writer commits a non-excluded event while reader is between query 1 and query 2.
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        db.execute(
            "INSERT INTO events(time, kind, change_id, data) VALUES(?1, 'conflict_found', ?2, '{\"paths\":[\"f.txt\"]}')",
            rusqlite::params![unix_now(), &change],
        )
        .unwrap();
        let concurrent_seq = db.last_insert_rowid();
        drop(db);

        std::fs::write(gate.join("go"), "").unwrap();
        (reader.join().unwrap(), concurrent_seq)
    });

    assert_eq!(first_res.code, 0, "{} {}", first_res.out, first_res.err);
    assert!(concurrent_seq > before_seq);
    let next = first_res.json["next"].as_i64().unwrap();
    assert_eq!(
        next, before_seq,
        "next must not jump past concurrent event {concurrent_seq}: {}",
        first_res.out
    );

    // Next poll from `next` must observe the concurrent event.
    let follow = lab
        .request(json!({
            "op": "events",
            "since": next,
            "change": change,
            "limit": 50,
            "exclude": ["main_advanced"],
        }))
        .json;
    let evs = follow["events"].as_array().unwrap();
    assert!(
        evs.iter()
            .any(|e| e["seq"] == concurrent_seq && e["kind"] == "conflict_found"),
        "concurrent event was lost: {follow}"
    );
}
