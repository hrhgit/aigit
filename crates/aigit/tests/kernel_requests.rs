//! Kernel request idempotency, request_id reuse and concurrency, crash
//! rollback, expiry, and protocol/format validation
//! (docs/core/acceptance.md #4, #108, #109, #114, #115, #127;
//! docs/core/commands.md).
mod common;

use common::{Lab, helper_version, queued};
use serde_json::json;
use std::time::{Duration, Instant};

// 4. 同一个版本、同一个请求重发，只记一次。
#[test]
fn resending_changes_nothing() {
    let lab = Lab::new("resend");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let version = lab.ok(&w, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = lab.change(&w);

    let again = lab.request(json!({"op": "publish", "change": change, "commit": version}));
    assert_eq!(again.code, 0, "{}", again.out);
    assert_eq!(again.json["added"], false);
    assert_eq!(again.json["versions"], 1);
    assert_eq!(lab.count("version", Some(&change)), 1);

    let enqueue =
        json!({"op": "enqueue", "change": change, "version": version, "request_id": "r-1"});
    let first = lab.request(enqueue.clone()).json;
    let second = lab.request(enqueue).json;
    assert_eq!(first, second);
    let third = lab
        .request(json!({"op": "enqueue", "change": change, "version": version}))
        .json;
    assert_eq!(third["entry"], first["entry"]);
    assert_eq!(lab.entries().len(), 1);
    assert_eq!(lab.count("enqueued", Some(&change)), 1);
}

#[test]
fn request_id_reuse_with_different_content_is_rejected() {
    let lab = Lab::new("request-reuse");
    let (_w, change, entry) = queued(&lab, "w1", 2, "two");
    let version = entry["version"].as_str().unwrap();
    let first = lab.request(json!({
        "op": "enqueue", "change": change, "version": version,
        "message": "first", "request_id": "reuse-me"
    }));
    assert_eq!(first.code, 0, "{}", first.out);

    // JSON key order and the transport id do not affect the request digest.
    let same = lab.run(&lab.repo(), &["request"], &[("AIGIT_NO_RUNNER", "1")], Some(&format!(
        r#"{{ "request_id":"reuse-me", "message":"first", "version":"{version}", "change":"{change}", "op":"enqueue" }}"#
    )));
    assert_eq!(same.json, first.json);

    let different = lab.request(json!({
        "op": "enqueue", "change": change, "version": version,
        "message": "different", "request_id": "reuse-me"
    }));
    assert_eq!(different.code, 1, "{}", different.out);
    assert_eq!(different.json["error"], "request_reused");
    assert!(
        different.json["message"]
            .as_str()
            .unwrap()
            .contains("reuse-me")
    );

    // A read does not save an answer under its request id: reusing that id for
    // another request succeeds instead of reporting request_reused.
    let read = lab.request(json!({
        "op": "queue", "all": true, "request_id": "read-only"
    }));
    assert_eq!(read.code, 0, "{}", read.out);
    let reuse = lab.request(json!({
        "op": "enqueue", "change": entry["change"], "version": version,
        "message": "after read", "request_id": "read-only"
    }));
    assert_eq!(reuse.code, 0, "{}", reuse.out);
    assert_ne!(reuse.json["error"], "request_reused");
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[test]
fn a_request_without_a_saved_digest_is_refused_after_upgrade() {
    let lab = Lab::new("old-request");
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute_batch(
        "DROP TABLE requests;
        CREATE TABLE requests(id TEXT PRIMARY KEY, response TEXT NOT NULL, time INTEGER NOT NULL);
        PRAGMA user_version=1100204805;",
    )
    .unwrap();
    db.execute("INSERT INTO requests VALUES('old', '{}', ?1)", [unix_now()])
        .unwrap();
    drop(db);
    let refused = lab.request(json!({"op": "cancel", "entry": 1, "request_id": "old"}));
    assert_eq!(refused.json["error"], "request_unknown", "{}", refused.out);
}

#[test]
fn requests_with_same_id_serialize_before_the_operation() {
    let lab = Lab::new("request-lock");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let published = lab.quiet(&w, &["publish"]);
    let first = json!({
        "op": "enqueue", "change": published["status"]["change"]["id"],
        "version": published["published"], "request_id": "concurrent"
    });
    let gate = lab.root.join("request-gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("request_checked={}", gate.display());

    std::thread::scope(|scope| {
        let first_run = scope.spawn(|| {
            lab.run(
                &lab.repo(),
                &["request"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                Some(&first.to_string()),
            )
        });
        let until = Instant::now() + Duration::from_secs(30);
        while !gate.join("reached").exists() {
            assert!(
                !first_run.is_finished() && Instant::now() < until,
                "timed out waiting for the first request"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        db.busy_timeout(Duration::ZERO).unwrap();
        let competing_write = db.execute_batch("BEGIN IMMEDIATE");
        if competing_write.is_ok() {
            db.execute_batch("ROLLBACK").unwrap();
        }
        let second_run = scope.spawn(|| lab.request(first.clone()));
        std::fs::write(gate.join("go"), "").unwrap();
        let first_result = first_run.join().unwrap();
        let second_result = second_run.join().unwrap();
        assert!(
            matches!(
                competing_write,
                Err(rusqlite::Error::SqliteFailure(error, _))
                    if error.code == rusqlite::ErrorCode::DatabaseBusy
            ),
            "the first request must hold a write transaction while checking the id"
        );
        assert_eq!(first_result.code, 0, "{}", first_result.out);
        assert_eq!(second_result.code, 0, "{}", second_result.out);
        assert_eq!(first_result.json, second_result.json);
    });
    assert_eq!(lab.entries().len(), 1);
    assert_eq!(lab.count("enqueued", None), 1);
}

#[test]
fn request_publish_retries_when_its_answer_was_not_recorded() {
    let lab = Lab::new("request-publish-crash");
    let change = "0123456789abcdef0123456789abcdef";
    let version = helper_version(
        &lab,
        change,
        &lab.main(),
        &lab.main(),
        "request.txt",
        "published\n",
    );
    let request = json!({
        "op": "publish", "change": change, "commit": version,
        "request_id": "publish-crash"
    });
    let died = lab.run(
        &lab.repo(),
        &["request"],
        &[("AIGIT_FAILPOINT", "request_before_record")],
        Some(&request.to_string()),
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    let reference = format!("refs/aigit/v/{change}/{version}");
    assert_eq!(lab.git(&lab.repo(), &["rev-parse", &reference]), version);

    // publish writes the git ref before its database row. Replaying safely
    // installs the missing row against that same ref.
    let replay = lab.request(request);
    assert_eq!(replay.code, 0, "{}", replay.out);
    assert_eq!(replay.json["added"], true);
    let shown = lab.ok(&lab.repo(), &["show", change]);
    assert_eq!(shown["versions"], 1);
    assert_eq!(shown["version"]["commit"], version);
    assert_eq!(lab.git(&lab.repo(), &["rev-parse", &reference]), version);
}

#[test]
fn a_request_without_an_answer_leaves_no_queue_entry() {
    let lab = Lab::new("request-rollback");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let published = lab.quiet(&w, &["publish"]);
    let request = json!({
        "op": "enqueue", "change": published["status"]["change"]["id"],
        "version": published["published"], "request_id": "enqueue-crash"
    });
    let died = lab.run(
        &lab.repo(),
        &["request"],
        &[("AIGIT_FAILPOINT", "request_before_record")],
        Some(&request.to_string()),
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    assert!(
        lab.quiet(&lab.repo(), &["queue", "ls", "--all"])["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let first = lab.request(request.clone());
    assert_eq!(first.code, 0, "{} {}", first.out, first.err);
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.request(request).json, first.json);
    assert_eq!(lab.entries().len(), 1);
    assert_eq!(lab.count("enqueued", None), 1);
}

#[test]
fn request_answers_older_than_seven_days_are_replaced() {
    let lab = Lab::new("request-expiry");
    let (_w, _change, entry) = queued(&lab, "w1", 2, "two");
    let version = entry["version"].as_str().unwrap();
    let first = lab.request(json!({
        "op": "enqueue", "change": entry["change"], "version": version,
        "message": "old", "request_id": "expires"
    }));
    assert_eq!(first.code, 0, "{}", first.out);
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute(
        "UPDATE requests SET time=?1 WHERE id='expires'",
        [unix_now() - 7 * 86400 - 1],
    )
    .unwrap();
    drop(db);

    let replay = lab.request(json!({
        "op": "enqueue", "change": entry["change"], "version": version,
        "message": "new", "request_id": "expires"
    }));
    assert_eq!(replay.code, 0, "{}", replay.out);
    assert_ne!(replay.json["error"], "request_reused");
    // The refreshed record now carries a digest, so reusing the same id with
    // different content is rejected.
    let conflict = lab.request(json!({
        "op": "enqueue", "change": entry["change"], "version": version,
        "message": "other", "request_id": "expires"
    }));
    assert_ne!(conflict.code, 0, "{}", conflict.out);
    assert_eq!(conflict.json["error"], "request_reused", "{}", conflict.out);
}

#[test]
fn a_request_written_for_a_newer_way_is_refused() {
    let lab = Lab::new("protocol");
    let (_w, change, _entry) = queued(&lab, "w1", 2, "two");

    // Any answer says which way this center reads up to.
    let main = lab.request(json!({"op": "main"}));
    assert_eq!(main.code, 0, "{}", main.out);
    assert_eq!(main.json["protocol"], 1);
    let said = lab.request(json!({"op": "main", "protocol": 1}));
    assert_eq!(said.code, 0, "{}", said.out);

    // Written for a way this center does not know: refused, nothing done.
    let newer = lab.request(json!({"op": "close", "change": change, "protocol": 2}));
    assert_eq!(newer.code, 1, "{}", newer.out);
    assert_eq!(newer.json["error"], "protocol");
    assert_eq!(newer.json["data"]["protocol"], 2);
    assert_eq!(newer.json["data"]["newest"], 1);
    let status = lab.request(json!({"op": "status", "change": change}));
    assert_eq!(status.json["change"]["state"], "open", "{}", status.out);

    let zero = lab.request(json!({"op": "main", "protocol": 0}));
    assert_eq!(zero.json["error"], "protocol", "{}", zero.out);
    let text = lab.request(json!({"op": "main", "protocol": "1"}));
    assert_eq!(text.json["error"], "usage", "{}", text.out);
}

#[test]
fn saying_the_first_way_is_the_same_request_as_not_saying() {
    let lab = Lab::new("protocol-id");
    let (_w, change, entry) = queued(&lab, "w1", 2, "two");
    let version = entry["version"].as_str().unwrap();
    let first = lab.request(json!({
        "op": "enqueue", "change": change, "version": version,
        "message": "m", "request_id": "same"
    }));
    assert_eq!(first.code, 0, "{}", first.out);
    let again = lab.request(json!({
        "op": "enqueue", "change": change, "version": version,
        "message": "m", "request_id": "same", "protocol": 1
    }));
    assert_eq!(again.code, 0, "{}", again.out);
    assert_eq!(again.json, first.json);
}

// 请求先核对格式再做事：版本不认、JSON 坏了、protocol 大到装不下、request_id 不是字符串，都什么也
// 不做；回答（包括出错的）顶层都说这个中心认到第几版。
#[test]
fn a_refused_request_does_nothing_first() {
    let lab = Lab::new("protocol-first");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let change = lab.change(&w);
    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w.to_str().unwrap()],
    );

    let newer = lab.request(json!({"op": "main", "protocol": 2}));
    assert_eq!(newer.json["error"], "protocol", "{}", newer.out);
    assert_eq!(newer.json["protocol"], 1, "{}", newer.out);
    let broken = lab.run(
        &lab.repo(),
        &["request"],
        &[("AIGIT_NO_RUNNER", "1")],
        Some("{not json"),
    );
    assert_ne!(broken.code, 0);
    assert_eq!(broken.json["protocol"], 1, "{}", broken.out);
    let huge = lab.request(json!({"op": "main", "protocol": u64::MAX}));
    assert_eq!(huge.json["error"], "protocol", "{}", huge.out);
    let id = lab.request(json!({"op": "main", "request_id": 7}));
    assert_eq!(id.json["error"], "usage", "{}", id.out);

    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let state: String = db
        .query_row("SELECT state FROM changes WHERE id=?1", [&change], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        state, "open",
        "none of them got as far as ending the change"
    );
}

// request_id 的 publish：冲突重算在写事务外执行，重算失败不回滚已提交的版本，重发返回保存的回答。
#[test]
fn request_id_publish_survives_conflict_refresh_error_and_replays_cleanly() {
    let lab = Lab::new("req-pub-refresh");
    let change = "0123456789abcdef0123456789abcdef";
    let version = helper_version(
        &lab,
        change,
        &lab.main(),
        &lab.main(),
        "request.txt",
        "published\n",
    );
    let req = json!({
        "op": "publish", "change": change, "commit": version,
        "request_id": "pub-refresh-err"
    });
    let first = lab.run(
        &lab.repo(),
        &["request"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_TEST_ERRORPOINT", "conflict_refresh"),
        ],
        Some(&req.to_string()),
    );
    assert_eq!(first.code, 0, "{} {}", first.out, first.err);
    assert_eq!(first.json["added"], true, "{}", first.out);
    assert!(
        first.err.contains("没能重算冲突：测试用冲突重算错误"),
        "{}",
        first.err
    );
    // Version is committed in DB and stale note remains for catch-up.
    let shown = lab.ok(&lab.repo(), &["show", change]);
    assert_eq!(shown["versions"], 1, "{shown}");
    // Replay returns the recorded answer identically.
    let replay = lab.request(req);
    assert_eq!(replay.code, 0, "{}", replay.out);
    assert_eq!(replay.json, first.json);

    // With an active conflict, publish with request_id refreshes conflicts and replay matches.
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "from w1");
    lab.quiet(&w1, &["publish"]);
    let c2 = "fedcba9876543210fedcba9876543210";
    let v2 = helper_version(
        &lab,
        c2,
        &lab.main(),
        &lab.main(),
        "f.txt",
        "1\nfrom c2\n3\n",
    );
    let req2 = json!({"op": "publish", "change": c2, "commit": v2, "request_id": "pub-conflict"});
    let r2 = lab.request(req2.clone());
    assert_eq!(r2.code, 0, "{}", r2.out);
    assert_eq!(
        r2.json["conflicts"].as_array().unwrap().len(),
        1,
        "{}",
        r2.out
    );
    assert_eq!(lab.request(req2).json, r2.json);
}

// 首次发版前，main、status 请求和 aigit status --json 都给出持久的 machine 号和统一的 merge_rules 指纹。
#[test]
fn main_and_status_expose_machine_and_merge_rules_before_first_publish() {
    let lab = Lab::new("machine-and-rules");
    let repo = lab.repo();
    let w = lab.connect("w1");

    let m1 = lab.request(json!({"op": "main"})).json;
    let machine = m1["machine"].as_str().unwrap().to_string();
    let rules1 = m1["merge_rules"].as_str().unwrap().to_string();
    assert_eq!(machine.len(), 32, "{m1}");
    assert_eq!(rules1.len(), 16, "{m1}");

    let st_before = lab.ok(&w, &["status"]);
    assert_eq!(st_before["machine"], machine.as_str(), "{st_before}");
    assert_eq!(st_before["merge_rules"], rules1.as_str(), "{st_before}");

    // Changing merge.* changes merge_rules everywhere while machine stays persistent.
    lab.git(&repo, &["config", "merge.default", "union"]);
    let m2 = lab.request(json!({"op": "main"})).json;
    let rules2 = m2["merge_rules"].as_str().unwrap().to_string();
    assert_eq!(m2["machine"], machine.as_str());
    assert_ne!(rules2, rules1);

    // After first publish, show.dir.machine and request status match the same machine & merge_rules.
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let change = lab.change(&w);
    let shown = lab.ok(&repo, &["show", &change]);
    assert_eq!(shown["dir"]["machine"], machine.as_str(), "{shown}");
    let req_st = lab.request(json!({"op": "status", "change": change})).json;
    assert_eq!(req_st["machine"], machine.as_str(), "{req_st}");
    assert_eq!(req_st["merge_rules"], rules2.as_str(), "{req_st}");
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
