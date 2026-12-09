//! What a request number gets (`docs/plugins/commands.md`, "请求号"): an
//! answer is kept under it only when the request changed something; the
//! queue entry a queue request got is kept for good, also when it was put
//! with another request's; a cancel can say which request's entry it means;
//! a `publish` answer reads the change as it is once its conflicts are done.
//! followups 119, 120, 136, 150; wdreview M13.
mod common;

use common::{Lab, queued};
use serde_json::json;
use std::time::{Duration, Instant};

fn sql(lab: &Lab, statement: &str) {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute_batch(statement).unwrap();
}

fn kept(lab: &Lab, id: &str) -> bool {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.query_row("SELECT 1 FROM requests WHERE id=?1", [id], |_| Ok(()))
        .is_ok()
}

/// 150: a cancel that found its request landing changed nothing, and is not
/// kept as that request number's answer: sent again once the request is
/// back in line, it cancels it.
#[test]
fn a_cancel_that_moved_nothing_is_done_again() {
    let lab = Lab::new("answers-cancel-landing");
    let (_w, _change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();
    sql(
        &lab,
        &format!("UPDATE queue SET state='landing' WHERE id={id}"),
    );
    let cancel = json!({"op": "cancel", "entry": id, "request_id": "up/cancel/1"});
    let first = lab.request(cancel.clone());
    assert_eq!(first.json["state"], "landing", "{}", first.out);
    assert!(!kept(&lab, "up/cancel/1"));

    // The landing did not happen (main moved, a runner died): back in line.
    sql(
        &lab,
        &format!("UPDATE queue SET state='queued' WHERE id={id}"),
    );
    let again = lab.request(cancel.clone());
    assert_eq!(again.json["state"], "canceled", "{}", again.out);
    assert!(kept(&lab, "up/cancel/1"));
    // Now it is kept: the same again is answered from it.
    assert_eq!(lab.request(cancel).json, again.json);
}

/// 120: `cancel` with `if_request` cancels only what that request asked
/// for; the entry having had a newer version put in its place is refused,
/// in the same write, and stays in line.
#[test]
fn a_cancel_for_one_request_spares_the_version_put_in_its_place() {
    let lab = Lab::new("answers-cancel-replaced");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let v1 = lab.quiet(&w, &["publish"]);
    let change = v1["status"]["change"]["id"].clone();
    let first = lab.request(json!({
        "op": "enqueue", "change": change, "version": v1["published"], "request_id": "r1"
    }));
    let id = first.json["entry"].as_i64().unwrap();
    lab.set_line(&w, "f.txt", 4, "four");
    let v2 = lab.quiet(&w, &["publish"]);
    let second = lab.request(json!({
        "op": "enqueue", "change": change, "version": v2["published"], "request_id": "r2"
    }));
    assert_eq!(second.json["entry"], id, "{}", second.out);

    let refused = lab.request(json!({"op": "cancel", "entry": id, "if_request": "r1"}));
    assert_eq!(refused.json["error"], "replaced", "{}", refused.out);
    assert_eq!(refused.json["data"]["request_id"], "r2", "{}", refused.out);
    assert_eq!(lab.entry(id)["state"], "queued");
    let stranger = lab.request(json!({"op": "cancel", "entry": id, "if_request": "nobody"}));
    assert_eq!(stranger.json["error"], "replaced", "{}", stranger.out);

    let done = lab.request(json!({"op": "cancel", "entry": id, "if_request": "r2"}));
    assert_eq!(done.json["state"], "canceled", "{}", done.out);
    let bad = lab.request(json!({"op": "cancel", "entry": id, "if_request": 3}));
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
}

/// 136: a request put with an entry another request is already in line
/// with gets that entry, and keeps it for good: its answer lost and the
/// 7-day record gone, asking by its number finds the entry, and sending it
/// again after the entry was turned down gets that entry, not a new one.
#[test]
fn a_request_put_with_another_finds_its_entry_for_good() {
    let lab = Lab::new("answers-merged");
    let (_w, change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();
    let ask = json!({
        "op": "enqueue", "change": change, "version": entry["version"], "request_id": "machine-b/7"
    });
    let merged = lab.request(ask.clone());
    assert_eq!(merged.json["entry"], id, "{}", merged.out);
    sql(&lab, "DELETE FROM requests");
    sql(
        &lab,
        &format!("UPDATE queue SET state='rejected' WHERE id={id}"),
    );

    let found = lab.request(json!({"op": "entry", "request_id": "machine-b/7"}));
    assert_eq!(found.json["entry"], id, "{}", found.out);
    assert_eq!(found.json["state"], "rejected", "{}", found.out);
    let again = lab.request(ask);
    assert_eq!(again.json["entry"], id, "{}", again.out);
    assert_eq!(lab.entries().len(), 1);
    let unknown = lab.request(json!({"op": "entry", "request_id": "never"}));
    assert_eq!(unknown.json["error"], "not_found", "{}", unknown.out);
}

/// M13 / 119: the answer to `publish` is read after its conflicts are
/// worked out, so a close that came in meanwhile is in it; sent again under
/// its number, it reads the change as it is then (a conflict found since is
/// in it), with nothing written back into the kept answer.
#[test]
fn a_publish_answer_is_the_change_as_it_is_once_done() {
    let lab = Lab::new("answers-publish");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "one");
    let p1 = lab.quiet(&w1, &["publish"]);
    let c1 = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    // Another version of c1, sent by request with a number.
    lab.set_line(&w1, "f.txt", 3, "three");
    lab.git(&w1, &["add", "-A"]);
    let tree = lab.git(&w1, &["write-tree"]);
    let base = p1["base"].as_str().unwrap();
    let msg = format!("t\n\nAigit-Change: {c1}\n");
    let commit = lab.git(&w1, &["commit-tree", &tree, "-p", base, "-m", &msg]);
    let publish = json!({
        "op": "publish", "change": c1, "commit": commit,
        "previous": p1["published"], "request_id": "pub-1"
    });
    let gate = lab.root.join("publish-gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("publish_after_refresh={}", gate.display());
    let answer = std::thread::scope(|scope| {
        let run = scope.spawn(|| {
            lab.run(
                &lab.repo(),
                &["request"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                Some(&publish.to_string()),
            )
        });
        let until = Instant::now() + Duration::from_secs(30);
        while !gate.join("reached").exists() {
            assert!(!run.is_finished() && Instant::now() < until, "never paused");
            std::thread::sleep(Duration::from_millis(10));
        }
        let entry = lab.request(json!({"op": "enqueue", "change": c1, "version": commit}));
        assert_eq!(entry.code, 0, "{}", entry.out);
        std::fs::write(gate.join("go"), "").unwrap();
        run.join().unwrap()
    });
    assert_eq!(answer.json["added"], true, "{}", answer.out);
    assert_eq!(answer.json["queue"]["state"], "queued", "{}", answer.out);
    assert!(answer.json["conflicts"].as_array().unwrap().is_empty());

    // A conflict found since: the replay reads it.
    lab.set_line(&w2, "f.txt", 3, "drei");
    lab.quiet(&w2, &["publish"]);
    let replay = lab.request(publish);
    assert_eq!(replay.json["added"], true, "{}", replay.out);
    assert_eq!(
        replay.json["conflicts"].as_array().map(Vec::len),
        Some(1),
        "{}",
        replay.out
    );
}

/// The answer kept for 7 days goes, but which entry a queue request got is
/// kept for good (`docs/plugins/commands.md`): sent again later, it gets the
/// same entry as it is now, not a second one; another content under the
/// same number is refused all the same.
#[test]
fn queue_request_ids_outlive_the_seven_day_answers() {
    let lab = Lab::new("request-expiry");
    let (_w, _change, entry) = queued(&lab, "w1", 2, "two");
    let version = entry["version"].as_str().unwrap();
    let ask = json!({
        "op": "enqueue", "change": entry["change"], "version": version,
        "message": "old", "request_id": "expires"
    });
    let first = lab.request(ask.clone());
    assert_eq!(first.code, 0, "{}", first.out);
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute(
        "UPDATE requests SET time=?1 WHERE id='expires'",
        [unix_now() - 7 * 86400 - 1],
    )
    .unwrap();
    drop(db);
    lab.ok(&lab.repo(), &["queue", "run"]);

    let again = lab.request(ask);
    assert_eq!(again.code, 0, "{}", again.out);
    assert_eq!(again.json["entry"], first.json["entry"]);
    assert_eq!(again.json["state"], "landed", "{}", again.out);
    assert_eq!(lab.entries().len(), 1);
    let other = lab.request(json!({
        "op": "enqueue", "change": entry["change"], "version": version,
        "message": "other", "request_id": "expires"
    }));
    assert_ne!(other.code, 0, "{}", other.out);
    assert_eq!(other.json["error"], "request_reused", "{}", other.out);
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// `op:"queue"` with `request_prefix` lists active `asked` rows matching the
/// prefix (including merged requests) without scanning ended/withdrawn/replaced ones.
#[test]
fn queue_request_prefix_lists_active_asked_entries_including_merged() {
    let lab = Lab::new("answers-queue-prefix");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");

    lab.set_line(&w1, "f.txt", 2, "one");
    let p1 = lab.quiet(&w1, &["publish"]);
    let c1 = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = p1["published"].as_str().unwrap().to_string();
    let e1 = lab.request(json!({
        "op": "enqueue", "change": c1, "version": v1, "request_id": "up/mA/1/land/v1"
    }));
    let id1 = e1.json["entry"].as_i64().unwrap();
    let merged = lab.request(json!({
        "op": "enqueue", "change": c1, "version": v1, "request_id": "up/mB/5/land/v1"
    }));
    assert_eq!(merged.json["entry"], id1, "{}", merged.out);

    // Ended entry (canceled) must not show up when all=false.
    lab.set_line(&w2, "f.txt", 4, "two");
    let p2 = lab.quiet(&w2, &["publish"]);
    let c2 = p2["status"]["change"]["id"].as_str().unwrap().to_string();
    let v2 = p2["published"].as_str().unwrap().to_string();
    let e2 = lab.request(json!({
        "op": "enqueue", "change": c2, "version": v2, "request_id": "up/mA/2/land/v2"
    }));
    let id2 = e2.json["entry"].as_i64().unwrap();
    lab.request(json!({"op": "cancel", "entry": id2, "if_request": "up/mA/2/land/v2"}));

    // In-place replaced request must exclude the old request_id and show only the current one.
    lab.set_line(&w3, "f.txt", 6, "three-a");
    let p3a = lab.quiet(&w3, &["publish"]);
    let c3 = p3a["status"]["change"]["id"].as_str().unwrap().to_string();
    let v3a = p3a["published"].as_str().unwrap().to_string();
    lab.request(json!({
        "op": "enqueue", "change": c3, "version": v3a, "request_id": "up/mA/3/land/v3a"
    }));
    lab.set_line(&w3, "f.txt", 6, "three-b");
    let p3b = lab.quiet(&w3, &["publish"]);
    let v3b = p3b["published"].as_str().unwrap().to_string();
    let e3b = lab.request(json!({
        "op": "enqueue", "change": c3, "version": v3b, "request_id": "up/mA/3/land/v3b"
    }));
    let id3 = e3b.json["entry"].as_i64().unwrap();

    let qa = lab.request(json!({"op": "queue", "request_prefix": "up/mA/"}));
    assert_eq!(qa.code, 0, "{}", qa.out);
    let rids_a: Vec<&str> = qa.json["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["request_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        rids_a,
        vec!["up/mA/1/land/v1", "up/mA/3/land/v3b"],
        "{}",
        qa.out
    );
    assert_eq!(qa.json["entries"][1]["entry"], id3);

    // Merged machine B sees entry 1 under its own request_id.
    let qb = lab.request(json!({"op": "queue", "request_prefix": "up/mB/"}));
    assert_eq!(qb.code, 0, "{}", qb.out);
    let entries_b = qb.json["entries"].as_array().unwrap();
    assert_eq!(entries_b.len(), 1, "{}", qb.out);
    assert_eq!(entries_b[0]["entry"], id1);
    assert_eq!(entries_b[0]["request_id"], "up/mB/5/land/v1");

    // Non-string request_prefix is rejected as usage.
    let bad = lab.request(json!({"op": "queue", "request_prefix": 42}));
    assert_ne!(bad.code, 0);
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
}

fn publish_line(lab: &Lab, name: &str, line: usize, text: &str) -> (String, String) {
    let w = lab.connect(name);
    lab.set_line(&w, "f.txt", line, text);
    let p = lab.quiet(&w, &["publish"]);
    (
        p["status"]["change"]["id"].as_str().unwrap().to_string(),
        p["published"].as_str().unwrap().to_string(),
    )
}

fn enqueue_with_rid(lab: &Lab, change: &str, version: &str, rid: &str) -> i64 {
    lab.request(json!({
        "op": "enqueue", "change": change, "version": version, "request_id": rid
    }))
    .json["entry"]
        .as_i64()
        .unwrap()
}

/// Shared-entry `cancel(if_request)`: withdrawing one requester leaves the entry
/// in line when another requester still wants it; once all withdraw, the entry cancels.
#[test]
fn shared_entry_cancel_withdraws_one_requester_until_all_withdraw() {
    let lab = Lab::new("answers-shared-cancel");

    // Case 1: A and B share entry 1; B withdraws -> entry stays and lands!
    let (c1, v1) = publish_line(&lab, "w1", 2, "shared-1");
    let id1 = enqueue_with_rid(&lab, &c1, &v1, "up/mA/1/land/v1");
    assert_eq!(enqueue_with_rid(&lab, &c1, &v1, "up/mB/5/land/v1"), id1);
    for _ in 0..2 {
        let wb =
            lab.request(json!({"op": "cancel", "entry": id1, "if_request": "up/mB/5/land/v1"}));
        assert_eq!(wb.code, 0, "{}", wb.out);
        assert_eq!(wb.json["withdrawn"], true, "{}", wb.out);
        assert_eq!(wb.json["state"], "queued", "{}", wb.out);
    }
    let qb = lab.request(json!({"op": "queue", "request_prefix": "up/mB/"}));
    assert!(qb.json["entries"].as_array().unwrap().is_empty());
    let eb_now = lab.request(json!({"op": "entry", "request_id": "up/mB/5/land/v1"}));
    assert_eq!(eb_now.json["withdrawn"], true, "{}", eb_now.out);
    let qa = lab.request(json!({"op": "queue", "request_prefix": "up/mA/"}));
    assert_eq!(qa.json["entries"].as_array().unwrap().len(), 1);
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id1)["state"], "landed");

    // Case 2: A and B share entry 2; B withdraws -> stays queued; then A withdraws -> canceled!
    let (c2, v2) = publish_line(&lab, "w2", 4, "shared-2");
    let id2 = enqueue_with_rid(&lab, &c2, &v2, "up/mA/2/land/v2");
    assert_eq!(enqueue_with_rid(&lab, &c2, &v2, "up/mB/6/land/v2"), id2);
    let c_b = lab.request(json!({"op": "cancel", "entry": id2, "if_request": "up/mB/6/land/v2"}));
    assert_eq!(c_b.json["withdrawn"], true);
    assert_eq!(c_b.json["state"], "queued");
    let c_a = lab.request(json!({"op": "cancel", "entry": id2, "if_request": "up/mA/2/land/v2"}));
    assert_eq!(c_a.json["withdrawn"], true);
    assert_eq!(c_a.json["state"], "canceled");

    // Case 3: Anonymous creator (no request_id) + B merged -> B withdraws -> stays queued and lands!
    let (c3, v3) = publish_line(&lab, "w3", 6, "shared-3");
    let id3 = lab
        .request(json!({"op": "enqueue", "change": c3, "version": v3}))
        .json["entry"]
        .as_i64()
        .unwrap();
    assert_eq!(enqueue_with_rid(&lab, &c3, &v3, "up/mB/7/land/v3"), id3);
    let c_b3 = lab.request(json!({"op": "cancel", "entry": id3, "if_request": "up/mB/7/land/v3"}));
    assert_eq!(c_b3.json["withdrawn"], true);
    assert_eq!(c_b3.json["state"], "queued");
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id3)["state"], "landed");
    lab.settle();

    // Case 4: Entry is genuinely in `landing` (live runner paused at `runner_landed`
    // holding `queue.lock`) -> cancel(if_request) does NOT mark withdrawn.
    let (c4, v4) = publish_line(&lab, "w4", 8, "landing-late");
    let id4 = enqueue_with_rid(&lab, &c4, &v4, "up/mA/4/land/v4");
    let gate = lab.root.join("gate-shared-landing");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("runner_landed={}", gate.display());
    let runner_res = std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &lab.repo(),
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("runner paused in landing", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "runner_landed pause point was never reached"
        );
        let late =
            lab.request(json!({"op": "cancel", "entry": id4, "if_request": "up/mA/4/land/v4"}));
        assert_eq!(late.code, 0, "{}", late.out);
        assert_eq!(late.json["state"], "landing", "{}", late.out);
        assert_eq!(late.json["withdrawn"], false, "{}", late.out);
        std::fs::write(gate.join("go"), "").unwrap();
        runner.join().unwrap()
    });
    assert_eq!(runner_res.code, 0, "{} {}", runner_res.out, runner_res.err);
    assert_eq!(lab.entry(id4)["state"], "landed");
    let e4 = lab.request(json!({"op": "entry", "request_id": "up/mA/4/land/v4"}));
    assert_eq!(e4.json["withdrawn"], false, "{}", e4.out);
}

/// `entry_from_row` returns `who` for revert/rollback entries, and `op:"entry"`
/// reconciles and reports `live` for landed entries (land, revert, rollback).
#[test]
fn entry_returns_who_for_revert_and_rollback_and_live_status() {
    let lab = Lab::new("answers-who-live");
    let base_main = lab.main();
    let (_w, _c, e1) = queued(&lab, "w1", 2, "two");
    let id1 = e1["entry"].as_i64().unwrap();
    // While queued, live is null.
    let q1 = lab.request(json!({"op": "entry", "entry": id1}));
    assert!(q1.json["live"].is_null(), "{}", q1.out);

    lab.ok(&lab.repo(), &["queue", "run"]);
    let landed1 = lab.request(json!({"op": "entry", "entry": id1}));
    assert_eq!(landed1.json["state"], "landed", "{}", landed1.out);
    assert_eq!(landed1.json["live"], true, "{}", landed1.out);
    let landing_sha = lab.main();

    // Revert with explicit `who` -> entry_from_row returns `who`.
    let rev = lab.request(json!({
        "op": "revert", "landing": landing_sha,
        "who": {"name": "rev-bot", "email": "rev@example.com"},
        "request_id": "up/mA/2/revert/x"
    }));
    assert_eq!(rev.code, 0, "{}", rev.out);
    let rev_id = rev.json["entry"].as_i64().unwrap();
    assert_eq!(rev.json["kind"], "revert", "{}", rev.out);
    assert_eq!(rev.json["who"]["name"], "rev-bot", "{}", rev.out);
    assert_eq!(rev.json["who"]["email"], "rev@example.com", "{}", rev.out);

    lab.ok(&lab.repo(), &["queue", "run"]);
    let rev_done = lab.request(json!({"op": "entry", "request_id": "up/mA/2/revert/x"}));
    assert_eq!(rev_done.json["state"], "landed", "{}", rev_done.out);
    assert_eq!(rev_done.json["live"], true, "{}", rev_done.out);
    assert_eq!(rev_done.json["who"]["name"], "rev-bot", "{}", rev_done.out);
    // Original landing is no longer live after revert!
    let landed1_after = lab.request(json!({"op": "entry", "entry": id1}));
    assert_eq!(landed1_after.json["live"], false, "{}", landed1_after.out);

    // Rollback with explicit `who` -> returns `who` and `live`; raw rewind makes `live: false`.
    let (_w2, _c2, _e2) = queued(&lab, "w2", 4, "four");
    lab.ok(&lab.repo(), &["queue", "run"]);
    let main_before_rb = lab.main();
    let rb = lab.request(json!({
        "op": "revert", "to": base_main, "upto": main_before_rb,
        "who": {"name": "rb-bot", "email": "rb@example.com"},
        "request_id": "up/mA/3/rollback/y"
    }));
    assert_eq!(rb.code, 0, "{}", rb.out);
    let rb_id = rb.json["entry"].as_i64().unwrap();
    assert_eq!(rb.json["kind"], "rollback", "{}", rb.out);
    assert_eq!(rb.json["who"]["name"], "rb-bot", "{}", rb.out);
    lab.ok(&lab.repo(), &["queue", "run"]);
    let rb_done = lab.request(json!({"op": "entry", "entry": rb_id}));
    assert_eq!(rb_done.json["state"], "landed", "{}", rb_done.out);
    assert_eq!(rb_done.json["live"], true, "{}", rb_done.out);
    // Raw git rewind past rollback commit -> op:"entry" reconciles and reports live: false!
    lab.git(
        &lab.repo(),
        &["update-ref", "refs/aigit/main", &main_before_rb],
    );
    let rb_rewound = lab.request(json!({"op": "entry", "entry": rb_id}));
    assert_eq!(rb_rewound.json["live"], false, "{}", rb_rewound.out);
    assert_eq!(rb_id, rb_done.json["entry"].as_i64().unwrap());
    assert_eq!(rev_id, rev_done.json["entry"].as_i64().unwrap());
}

/// `enqueue`, `revert`, and late `cancel` return the same entry shape as `op:"entry"`
/// including `live` (null while not landed, true while live on main, false after revert/rewind).
#[test]
fn enqueue_revert_and_late_cancel_answers_include_live() {
    let lab = Lab::new("answers-live-shape");
    let base_main = lab.main();
    let (c1, v1) = publish_line(&lab, "w1", 2, "live-v1");
    let ask_first = json!({
        "op": "enqueue", "change": c1, "version": v1, "request_id": "up/mA/1/land/v1"
    });
    let first = lab.request(ask_first.clone());
    assert_eq!(first.code, 0, "{}", first.out);
    assert!(
        first.json.get("live").is_some_and(|v| v.is_null()),
        "{}",
        first.out
    );
    let id1 = first.json["entry"].as_i64().unwrap();

    // Merged requester (`moved == false`, recorded in `asked` only).
    let ask_merged = json!({
        "op": "enqueue", "change": c1, "version": v1, "request_id": "up/mB/1/land/v1"
    });
    let merged = lab.request(ask_merged.clone());
    assert_eq!(merged.json["entry"], id1, "{}", merged.out);
    assert!(
        merged.json.get("live").is_some_and(|v| v.is_null()),
        "{}",
        merged.out
    );

    // Land entry 1 and expire 7-day `requests` cache for `ask_first`.
    lab.ok(&lab.repo(), &["queue", "run"]);
    let landing1 = lab.main();
    sql(&lab, "DELETE FROM requests");

    // While landing1 is live on main: replay enqueue and late cancel all report `live: true`.
    let replay_live = lab.request(ask_merged.clone());
    assert_eq!(replay_live.json["state"], "landed", "{}", replay_live.out);
    assert_eq!(replay_live.json["live"], true, "{}", replay_live.out);
    let cancel_live = lab.request(json!({
        "op": "cancel", "entry": id1, "if_request": "up/mB/1/land/v1"
    }));
    assert_eq!(cancel_live.json["state"], "landed", "{}", cancel_live.out);
    assert_eq!(cancel_live.json["live"], true, "{}", cancel_live.out);

    // Revert landing1 -> landing1 is no longer live on main.
    let ask_rev = json!({
        "op": "revert", "landing": landing1, "request_id": "up/mA/2/revert/l1"
    });
    let rev = lab.request(ask_rev.clone());
    assert_eq!(rev.code, 0, "{}", rev.out);
    assert!(
        rev.json.get("live").is_some_and(|v| v.is_null()),
        "{}",
        rev.out
    );
    lab.ok(&lab.repo(), &["queue", "run"]);
    sql(&lab, "DELETE FROM requests");

    // Replaying enqueue (both merged and expired first) reports `live: false`.
    let replay_reverted = lab.request(ask_merged);
    assert_eq!(
        replay_reverted.json["state"], "landed",
        "{}",
        replay_reverted.out
    );
    assert_eq!(
        replay_reverted.json["live"], false,
        "{}",
        replay_reverted.out
    );
    let replay_first = lab.request(ask_first);
    assert_eq!(replay_first.json["state"], "landed", "{}", replay_first.out);
    assert_eq!(replay_first.json["live"], false, "{}", replay_first.out);

    // Late cancel (with entry+if_request, if_request only, and entry only) all report `live: false`.
    for req in [
        json!({"op": "cancel", "entry": id1, "if_request": "up/mB/1/land/v1"}),
        json!({"op": "cancel", "if_request": "up/mA/1/land/v1"}),
        json!({"op": "cancel", "entry": id1}),
    ] {
        let late = lab.request(req.clone());
        assert_eq!(late.code, 0, "{req}: {}", late.out);
        assert_eq!(late.json["state"], "landed", "{req}: {}", late.out);
        assert_eq!(late.json["live"], false, "{req}: {}", late.out);
    }

    // Replaying landed revert reports `live: true`; rollback rewound via raw git reports `live: false`.
    let rev_replay = lab.request(ask_rev);
    assert_eq!(rev_replay.json["state"], "landed", "{}", rev_replay.out);
    assert_eq!(rev_replay.json["live"], true, "{}", rev_replay.out);

    let (_w2, _c2, _e2) = queued(&lab, "w2", 4, "for-rollback");
    lab.ok(&lab.repo(), &["queue", "run"]);
    let main_before_rb = lab.main();
    let ask_rb = json!({
        "op": "revert", "to": base_main, "upto": main_before_rb, "request_id": "up/mA/3/rollback/b"
    });
    let rb = lab.request(ask_rb.clone());
    assert!(
        rb.json.get("live").is_some_and(|v| v.is_null()),
        "{}",
        rb.out
    );
    lab.ok(&lab.repo(), &["queue", "run"]);
    sql(&lab, "DELETE FROM requests");
    let rb_live = lab.request(ask_rb.clone());
    assert_eq!(rb_live.json["state"], "landed", "{}", rb_live.out);
    assert_eq!(rb_live.json["live"], true, "{}", rb_live.out);
    lab.git(
        &lab.repo(),
        &["update-ref", "refs/aigit/main", &main_before_rb],
    );
    let rb_replay = lab.request(ask_rb);
    assert_eq!(rb_replay.json["state"], "landed", "{}", rb_replay.out);
    assert_eq!(rb_replay.json["live"], false, "{}", rb_replay.out);
}
