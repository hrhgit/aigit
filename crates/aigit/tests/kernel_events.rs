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
        "protocol": 2,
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
    // It may stop short of `before_seq`: past left-out events the place
    // jumps only as far as is already on the disk.
    assert!(
        next <= before_seq,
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

/// Events put straight into the data, as nothing else hands them out:
/// none of them is on the disk yet (`events_durable` stays where it was).
fn seed_events(lab: &Lab, n: usize) -> (i64, i64) {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let durable: i64 = db
        .query_row(
            "SELECT COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key='events_durable'), 0)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    for _ in 0..n {
        db.execute(
            "INSERT INTO events(time, kind, change_id, data) VALUES(?1, 'note', NULL, '{}')",
            [unix_now()],
        )
        .unwrap();
    }
    (durable, db.last_insert_rowid())
}

fn durable(lab: &Lab) -> i64 {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.query_row(
        "SELECT CAST(value AS INTEGER) FROM meta WHERE key='events_durable'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

// M11: a reader that saw the durable mark low and was overtaken while it
// waited for the write lock does not pull the mark back down.
#[test]
fn the_durable_mark_only_goes_up() {
    let lab = Lab::new("durable-up");
    lab.connect("w1");
    let (low, newest) = seed_events(&lab, 6);
    let gate = lab.root.join("durable-gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("durable_checked={}", gate.display());
    let short = json!({"protocol": 2, "op": "events", "since": low, "limit": 2}).to_string();
    let slow = std::thread::scope(|s| {
        let reader = s.spawn(|| {
            lab.run(
                &lab.repo(),
                &["request"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                Some(&short),
            )
        });
        lab.wait_until("reader checked the mark", || {
            gate.join("reached").exists() || reader.is_finished()
        });
        assert!(gate.join("reached").exists(), "pause point must be hit");
        let all = lab.request(json!({"op": "events", "since": low, "limit": 100}));
        assert_eq!(all.json["next"], newest, "{}", all.out);
        assert_eq!(durable(&lab), newest);
        std::fs::write(gate.join("go"), "").unwrap();
        reader.join().unwrap()
    });
    assert_eq!(slow.json["next"], low + 2, "{}", slow.out);
    assert_eq!(durable(&lab), newest, "the mark went back down");
}

// #8/#9: `changes` with `events` reads both in one go and, when everything it
// hands out is already on the disk, writes nothing; the reader's place is
// its own (`since`), nothing kept for it moves.
#[test]
fn status_with_events_reads_once_and_writes_nothing_when_all_is_on_disk() {
    let lab = Lab::new("status-events");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "mine");
    lab.quiet(&w, &["sync"]);
    let change = lab.change(&w);
    let ask = json!({"op": "changes", "ids": [change],
        "events": {"since": 0, "exclude": ["main_advanced"]}});
    let first = lab.request(ask.clone());
    assert_eq!(first.code, 0, "{}", first.out);
    let evs = first.json["events"].as_array().unwrap();
    assert!(evs.iter().any(|e| e["kind"] == "opened"), "{}", first.out);
    assert_eq!(first.json["changes"][0]["id"], change);
    let next = first.json["next"].as_i64().unwrap();
    assert!(durable(&lab) >= next);

    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let version = |db: &rusqlite::Connection| -> i64 {
        db.query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap()
    };
    let before = version(&db);
    let again = lab.request(ask);
    assert_eq!(again.json["events"], first.json["events"], "{}", again.out);
    assert_eq!(version(&db), before, "a read with all on the disk wrote");

    let bad = lab.request(json!({"op": "changes", "ids": [change], "events": 3}));
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
}

// L10: every event number an answer hands out, `opened_seq` too, is on the
// disk before the answer leaves.
#[test]
fn a_handed_out_opened_seq_is_on_the_disk() {
    let lab = Lab::new("opened-durable");
    let w = lab.connect("w1");
    let (_, newest) = seed_events(&lab, 3);
    lab.set_line(&w, "f.txt", 2, "mine");
    let published = lab.quiet(&w, &["publish"]);
    let opened = published["status"]["change"]["opened_seq"]
        .as_i64()
        .unwrap();
    assert!(opened > newest, "{published}");
    assert!(durable(&lab) >= opened, "{published}");
}
