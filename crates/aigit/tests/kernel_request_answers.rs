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
