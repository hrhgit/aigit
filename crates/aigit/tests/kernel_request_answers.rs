//! Unified `expect` conditional writes, removed parameter/op rejections,
//! `publish` post-refresh answer freshness, and `who` on revert/rollback entries.
mod common;

use common::{Lab, helper_version, queued};
use serde_json::json;
use std::time::{Duration, Instant};

/// `publish` with `expect.latest` (SHA or `null`) and `close` with `expect.queued: false`,
/// plus rejection of old parameter names (`previous`, `unless_queued`, `if_request`,
/// `request_prefix`, `request_id`) and removed read ops (`status`, `show`, `latest`).
#[test]
fn expect_conditional_writes_and_removed_params_contract() {
    let lab = Lab::new("expect-and-removed");
    let main = lab.main();
    let change = "11223344556677889900aabbccddeeff";
    let v1 = helper_version(&lab, change, &main, &main, "f.txt", "1\nv1\n3\n");
    let v2 = helper_version(&lab, change, &main, &main, "f.txt", "1\nv2\n3\n");

    // 1. Old `previous` on publish -> unified unknown-param `usage` naming `previous`.
    let old_prev = lab.request(json!({
        "op": "publish", "change": change, "commit": v1, "previous": ""
    }));
    assert_eq!(old_prev.code, 1, "{}", old_prev.out);
    assert_eq!(old_prev.json["error"], "usage", "{}", old_prev.out);
    assert!(
        old_prev.json["message"]
            .as_str()
            .unwrap()
            .contains("previous"),
        "{}",
        old_prev.out
    );

    // 2. Non-object or unknown key in `expect` -> `usage`.
    let bad_obj = lab.request(json!({
        "op": "publish", "change": change, "commit": v1, "expect": "nope"
    }));
    assert_eq!(bad_obj.json["error"], "usage", "{}", bad_obj.out);
    let bad_key = lab.request(json!({
        "op": "publish", "change": change, "commit": v1, "expect": {"queued": false}
    }));
    assert_eq!(bad_key.json["error"], "usage", "{}", bad_key.out);
    let bad_val = lab.request(json!({
        "op": "publish", "change": change, "commit": v1, "expect": {"latest": 123}
    }));
    assert_eq!(bad_val.json["error"], "usage", "{}", bad_val.out);

    // 3. `publish` on brand-new change expecting non-null latest -> `changed`, data.latest == null.
    let mismatch_first = lab.request(json!({
        "op": "publish", "change": change, "commit": v1, "expect": {"latest": "deadbeef"}
    }));
    assert_eq!(mismatch_first.code, 1, "{}", mismatch_first.out);
    assert_eq!(
        mismatch_first.json["error"], "changed",
        "{}",
        mismatch_first.out
    );
    assert!(
        mismatch_first.json["data"]["latest"].is_null(),
        "{}",
        mismatch_first.out
    );

    // 4. `publish` on brand-new change with `expect.latest: null` succeeds.
    let ok_first = lab.request(json!({
        "op": "publish", "change": change, "commit": v1, "expect": {"latest": null}
    }));
    assert_eq!(ok_first.code, 0, "{}", ok_first.out);
    assert_eq!(ok_first.json["added"], true);
    assert_eq!(ok_first.json["latest"]["commit"], v1);

    // 5. `publish` v2 expecting `null` (stale) -> `changed`, data.latest == v1.
    let mismatch_second = lab.request(json!({
        "op": "publish", "change": change, "commit": v2, "expect": {"latest": null}
    }));
    assert_eq!(mismatch_second.code, 1, "{}", mismatch_second.out);
    assert_eq!(
        mismatch_second.json["error"], "changed",
        "{}",
        mismatch_second.out
    );
    assert_eq!(
        mismatch_second.json["data"]["latest"], v1,
        "{}",
        mismatch_second.out
    );

    // 6. `publish` v2 expecting `v1` succeeds; repeating same v2 request is idempotent.
    let ok_second = lab.request(json!({
        "op": "publish", "change": change, "commit": v2, "expect": {"latest": v1}
    }));
    assert_eq!(ok_second.code, 0, "{}", ok_second.out);
    assert_eq!(ok_second.json["added"], true);
    let repeat_second = lab.request(json!({
        "op": "publish", "change": change, "commit": v2, "expect": {"latest": v1}
    }));
    assert_eq!(repeat_second.code, 0, "{}", repeat_second.out);
    assert_eq!(repeat_second.json["added"], false);

    // 7. Enqueue v2 (with a hook so it stays queued), then test `close` with `expect.queued`.
    lab.hook("cat > /dev/null; exit 0");
    let enq = lab.request(json!({"op": "enqueue", "change": change, "version": v2}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    let entry_id = enq.json["entry"].as_i64().unwrap();

    // Old `unless_queued` -> unified unknown-param `usage` naming `unless_queued`.
    let old_uq = lab.request(json!({
        "op": "close", "change": change, "unless_queued": true
    }));
    assert_eq!(old_uq.json["error"], "usage", "{}", old_uq.out);
    assert!(
        old_uq.json["message"]
            .as_str()
            .unwrap()
            .contains("unless_queued"),
        "{}",
        old_uq.out
    );

    // `expect.queued: true`, unknown key, or non-bool -> `usage`.
    for bad in [
        json!({"op": "close", "change": change, "expect": {"queued": true}}),
        json!({"op": "close", "change": change, "expect": {"queued": "false"}}),
        json!({"op": "close", "change": change, "expect": {"latest": null}}),
    ] {
        let r = lab.request(bad);
        assert_eq!(r.json["error"], "usage", "{}", r.out);
    }

    // `expect.queued: false` while queued -> `changed` with `data.queued: true`, change stays open!
    let blocked = lab.request(json!({
        "op": "close", "change": change, "expect": {"queued": false}
    }));
    assert_eq!(blocked.code, 1, "{}", blocked.out);
    assert_eq!(blocked.json["error"], "changed", "{}", blocked.out);
    assert_eq!(blocked.json["data"]["queued"], true, "{}", blocked.out);
    let check_open = lab.request(json!({"op": "changes", "ids": [change]}));
    assert_eq!(check_open.json["changes"][0]["state"], "open");

    // Cancel entry, then `close` with `expect.queued: false` succeeds!
    assert_eq!(
        lab.request(json!({"op": "cancel", "entry": entry_id})).code,
        0
    );
    let closed = lab.request(json!({
        "op": "close", "change": change, "reason": "done", "expect": {"queued": false}
    }));
    assert_eq!(closed.code, 0, "{}", closed.out);
    assert_eq!(closed.json["state"], "closed", "{}", closed.out);

    // 8. Removed request-id params & removed ops all return `usage`.
    for removed in [
        json!({"op": "queue", "request_prefix": "up/"}),
        json!({"op": "cancel", "entry": entry_id, "if_request": "r1"}),
        json!({"op": "enqueue", "change": change, "version": v2, "request_id": "r1"}),
        json!({"op": "status", "change": change}),
        json!({"op": "show", "id": change}),
        json!({"op": "latest", "open": true}),
        json!({"op": "entry", "entry": entry_id}),
        json!({"op": "revert", "landing": main}),
        json!({"op": "retry", "entry": entry_id}),
    ] {
        let r = lab.request(removed);
        assert_eq!(r.code, 1, "{}", r.out);
        assert_eq!(r.json["error"], "usage", "{}", r.out);
    }
}

/// M13 / 119: the answer to `publish` is read after its conflicts are
/// worked out, so an enqueue that came in meanwhile is in it; content-idempotent
/// repeat returns fresh conflicts with `added: false`.
#[test]
fn a_publish_answer_is_the_change_as_it_is_once_done() {
    let lab = Lab::new("answers-publish");
    lab.hook("cat > /dev/null; exit 0");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "one");
    let p1 = lab.quiet(&w1, &["publish"]);
    let c1 = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    lab.set_line(&w1, "f.txt", 3, "three");
    lab.git(&w1, &["add", "-A"]);
    let tree = lab.git(&w1, &["write-tree"]);
    let base = p1["base"].as_str().unwrap();
    let msg = format!("t\n\nAigit-Change: {c1}\n");
    let commit = lab.git(&w1, &["commit-tree", &tree, "-p", base, "-m", &msg]);
    let publish = json!({
        "protocol": 2, "op": "publish", "change": c1, "commit": commit,
        "expect": {"latest": p1["published"]},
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

    // A conflict found since: repeating the same commit reads fresh conflicts.
    lab.set_line(&w2, "f.txt", 3, "drei");
    lab.quiet(&w2, &["publish"]);
    let replay = lab.request(publish);
    assert_eq!(replay.json["added"], false, "{}", replay.out);
    assert_eq!(
        replay.json["conflicts"].as_array().map(Vec::len),
        Some(1),
        "{}",
        replay.out
    );
}

/// `entry_from_row` returns `who` for revert/rollback entries and omits removed
/// request-id/live fields (`request_id`, `live`, `withdrawn`, `replaced`, `queued`).
#[test]
fn entry_returns_who_for_revert_and_rollback_without_removed_fields() {
    let lab = Lab::new("answers-who");
    let base_main = lab.main();
    let (_w, _c, e1) = queued(&lab, "w1", 2, "two");
    let id1 = e1["entry"].as_i64().unwrap();
    let q1 = lab.request(json!({"op": "queue", "entry": id1}));
    let q1_entry = &q1.json["entries"][0];
    for gone in ["request_id", "live", "withdrawn", "replaced", "queued"] {
        assert!(
            q1_entry.get(gone).is_none(),
            "unexpected {gone}: {}",
            q1.out
        );
    }

    let landing_sha = lab.main();

    // Revert with explicit `who` -> entry returns `who`.
    let rev = lab.request(json!({
        "op": "enqueue", "revert": landing_sha,
        "who": {"name": "rev-bot", "email": "rev@example.com"},
    }));
    assert_eq!(rev.code, 0, "{}", rev.out);
    let rev_id = rev.json["entry"].as_i64().unwrap();
    assert_eq!(rev.json["kind"], "revert", "{}", rev.out);
    assert_eq!(rev.json["who"]["name"], "rev-bot", "{}", rev.out);
    assert_eq!(rev.json["who"]["email"], "rev@example.com", "{}", rev.out);

    let rev_done = lab.request(json!({"op": "queue", "entry": rev_id}));
    let rev_entry = &rev_done.json["entries"][0];
    assert_eq!(rev_entry["state"], "landed", "{}", rev_done.out);
    assert_eq!(rev_entry["who"]["name"], "rev-bot", "{}", rev_done.out);

    // Rollback with explicit `who` -> returns `who`.
    let (_w2, _c2, _e2) = queued(&lab, "w2", 4, "four");
    let main_before_rb = lab.main();
    let rb = lab.request(json!({
        "op": "enqueue", "to": base_main, "expect": {"main": main_before_rb},
        "who": {"name": "rb-bot", "email": "rb@example.com"},
    }));
    assert_eq!(rb.code, 0, "{}", rb.out);
    let rb_id = rb.json["entry"].as_i64().unwrap();
    assert_eq!(rb.json["kind"], "rollback", "{}", rb.out);
    assert_eq!(rb.json["who"]["name"], "rb-bot", "{}", rb.out);
    let rb_done = lab.request(json!({"op": "queue", "entry": rb_id}));
    let rb_entry = &rb_done.json["entries"][0];
    assert_eq!(rb_entry["state"], "landed", "{}", rb_done.out);
    assert_eq!(rb_entry["who"]["name"], "rb-bot", "{}", rb_done.out);
}
