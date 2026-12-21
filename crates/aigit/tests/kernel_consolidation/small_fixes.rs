//! Regression tests for post-consolidation kernel small fixes:
//! 1. Strict parameter type checks and nested object key validation in `request::check`.
//! 2. `cancel` checks `expect.version` even on already-ended entries.
//! 3. `changes` with `events` and `ids` only returns those changes' events (never center-level).
//! 6. `revert` default subject uses the reverted landing commit's own subject line.
use crate::common::Lab;
use serde_json::json;

fn assert_usage(lab: &Lab, req: serde_json::Value, needles: &[&str]) {
    let r = lab.request(req.clone());
    assert_eq!(r.code, 1, "req={req} out={}", r.out);
    assert_eq!(r.json["error"], "usage", "req={req} out={}", r.out);
    let msg = r.json["message"].as_str().unwrap_or("");
    for needle in needles {
        assert!(
            msg.contains(needle),
            "message must contain `{needle}` for req={req}, got: {msg}"
        );
    }
}

#[test]
fn request_check_rejects_wrong_param_types() {
    let lab = Lab::new("sf1-param-types");
    let main = lab.main();
    let tree = lab.git(&lab.repo(), &["rev-parse", &format!("{main}^{{tree}}")]);
    let cid = "0123456789abcdef0123456789abcdef";

    // Wrong types that previously silently fell back to defaults in `Args::int`/`flag`/`text`:
    let cases = [
        (json!({"op": "events", "since": "abc"}), "since", "整数"),
        (json!({"op": "events", "limit": "10"}), "limit", "整数"),
        (json!({"op": "events", "change": 123}), "change", "字符串"),
        (
            json!({"op": "events", "on_disk": "true"}),
            "on_disk",
            "布尔",
        ),
        (
            json!({"op": "advance", "commit": main, "merge": "true"}),
            "merge",
            "布尔",
        ),
        (
            json!({"op": "advance", "commit": main, "message": 123}),
            "message",
            "字符串",
        ),
        (
            json!({"op": "publish", "change": cid, "commit": main, "title": 123}),
            "title",
            "字符串",
        ),
        (
            json!({"op": "publish", "change": cid, "commit": main, "head": 456}),
            "head",
            "字符串",
        ),
        (
            json!({"op": "close", "change": cid, "reason": 123}),
            "reason",
            "字符串",
        ),
        (
            json!({"op": "enqueue", "change": cid, "version": main, "message": 123}),
            "message",
            "字符串",
        ),
        (
            json!({"op": "enqueue", "change": cid, "version": main, "files": "3"}),
            "files",
            "整数",
        ),
        (
            json!({"op": "merge", "tree": 123, "base": tree}),
            "tree",
            "字符串",
        ),
        (
            json!({"op": "merge", "tree": tree, "base": 123}),
            "base",
            "字符串",
        ),
        (
            json!({"op": "changes", "open": true, "events": {"since": "abc"}}),
            "since",
            "整数",
        ),
        (
            json!({"op": "changes", "open": true, "events": {"limit": "5"}}),
            "limit",
            "整数",
        ),
        (
            json!({"op": "changes", "open": true, "events": {"on_disk": "true"}}),
            "on_disk",
            "布尔",
        ),
        (
            json!({"op": "changes", "open": true, "events": {"kinds": "opened"}}),
            "kinds",
            "字符串列表",
        ),
        (
            json!({"op": "publish", "change": cid, "commit": main, "dir": {"path": 123}}),
            "path",
            "字符串",
        ),
        (
            json!({"op": "advance", "commit": main, "who": {"name": 123}}),
            "name",
            "字符串",
        ),
        (
            json!({"op": "advance", "commit": main, "expect": {"main": null}}),
            "main",
            "字符串",
        ),
    ];
    for (req, key, want_type) in cases {
        assert_usage(&lab, req, &[key, want_type]);
    }
}

#[test]
fn request_check_rejects_unknown_nested_keys() {
    let lab = Lab::new("sf1-nested-keys");
    let main = lab.main();
    let cid = "0123456789abcdef0123456789abcdef";

    // Unknown keys inside nested objects (`publish.dir`, `changes.events`, `expect`, `who`).
    let bad_nested = [
        (
            json!({"op": "publish", "change": cid, "commit": main, "dir": {"path": "/x", "extra_dir_key": 1}}),
            "extra_dir_key",
        ),
        (
            json!({"op": "changes", "open": true, "events": {"since": 0, "extra_ev_key": 1}}),
            "extra_ev_key",
        ),
        (
            json!({"op": "cancel", "entry": 1, "expect": {"extra_exp_key": 1}}),
            "extra_exp_key",
        ),
        (
            json!({"op": "advance", "commit": main, "who": {"name": "a", "extra_who_key": 1}}),
            "extra_who_key",
        ),
    ];
    for (req, bad_key) in bad_nested {
        assert_usage(&lab, req, &[bad_key]);
    }
}

#[test]
fn cancel_checks_expect_version_even_on_ended_entries() {
    let lab = Lab::new("sf2-cancel-ended-expect");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let land = lab.quiet(&w, &["land"]);
    let id = land["entry"]["entry"].as_i64().unwrap();
    let v1 = land["entry"]["version"].as_str().unwrap().to_string();
    assert_eq!(lab.entry(id)["state"], "landed");

    // Ended `land` entry with mismatched `expect.version` must fail with `changed`.
    let bogus = "0".repeat(40);
    for wrong in [json!(bogus), json!(null)] {
        let bad = lab.request(json!({
            "op": "cancel", "entry": id, "expect": {"version": wrong}
        }));
        assert_eq!(bad.code, 1, "{}", bad.out);
        assert_eq!(bad.json["error"], "changed", "{}", bad.out);
        assert_eq!(bad.json["data"]["version"], v1, "{}", bad.out);
    }

    // Ended `land` entry with matching `expect.version` or no `expect` returns existing state.
    let ok_match = lab.request(json!({
        "op": "cancel", "entry": id, "expect": {"version": v1}
    }));
    assert_eq!(ok_match.code, 0, "{}", ok_match.out);
    assert_eq!(ok_match.json["state"], "landed", "{}", ok_match.out);

    let ok_plain = lab.request(json!({"op": "cancel", "entry": id}));
    assert_eq!(ok_plain.code, 0, "{}", ok_plain.out);
    assert_eq!(ok_plain.json["state"], "landed", "{}", ok_plain.out);

    // Also verify a canceled entry and a non-land (revert) ended entry.
    lab.git(&lab.repo(), &["config", "--add", "aigit.preLand", "gate"]);
    let w2 = lab.connect("w2");
    lab.set_line(&w2, "f.txt", 4, "four");
    let e2 = lab.quiet(&w2, &["land", "--no-wait"])["entry"].clone();
    let id2 = e2["entry"].as_i64().unwrap();
    let v2 = e2["version"].as_str().unwrap().to_string();
    assert_eq!(lab.request(json!({"op": "cancel", "entry": id2})).code, 0);
    let bad_canceled = lab.request(json!({
        "op": "cancel", "entry": id2, "expect": {"version": bogus}
    }));
    assert_eq!(bad_canceled.code, 1, "{}", bad_canceled.out);
    assert_eq!(
        bad_canceled.json["error"], "changed",
        "{}",
        bad_canceled.out
    );
    assert_eq!(
        bad_canceled.json["data"]["version"], v2,
        "{}",
        bad_canceled.out
    );

    let landed_sha = lab.main();
    let rev = lab.request(json!({"op": "enqueue", "revert": landed_sha}));
    let rev_id = rev.json["entry"].as_i64().unwrap();
    assert_eq!(
        lab.request(json!({"op": "cancel", "entry": rev_id})).code,
        0
    );
    let bad_rev = lab.request(json!({
        "op": "cancel", "entry": rev_id, "expect": {"version": v1}
    }));
    assert_eq!(bad_rev.code, 1, "{}", bad_rev.out);
    assert_eq!(bad_rev.json["error"], "changed", "{}", bad_rev.out);
    assert!(bad_rev.json["data"]["version"].is_null(), "{}", bad_rev.out);
    let ok_rev = lab.request(json!({
        "op": "cancel", "entry": rev_id, "expect": {"version": null}
    }));
    assert_eq!(ok_rev.code, 0, "{}", ok_rev.out);
    assert_eq!(ok_rev.json["state"], "canceled", "{}", ok_rev.out);
}

#[test]
fn changes_with_events_and_ids_excludes_center_level_events() {
    let lab = Lab::new("sf3-changes-events-ids");
    // Generate center-level events (`dir_connected`, `main_advanced`) and two changes.
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.quiet(&w1, &["land"]);
    lab.settle();
    lab.set_line(&w2, "f.txt", 4, "two");
    lab.quiet(&w2, &["publish"]);
    let c2 = lab.change(&w2);
    let w3 = lab.connect("w3");
    lab.set_line(&w3, "f.txt", 6, "three");
    lab.quiet(&w3, &["publish"]);
    let c3 = lab.change(&w3);

    // 1. `ids` containing only nonexistent change -> no events (not even center-level).
    let missing = "deadbeef01234567deadbeef01234567";
    let r_miss = lab.request(json!({
        "op": "changes",
        "ids": [missing],
        "events": {"since": 0, "limit": 200}
    }));
    assert_eq!(r_miss.code, 0, "{}", r_miss.out);
    assert_eq!(
        r_miss.json["events"],
        json!([]),
        "nonexistent ids must not include center-level events: {}",
        r_miss.out
    );

    // 2. `ids` with one existing change -> only that change's events, no center-level (`change: null`).
    let r_one = lab.request(json!({
        "op": "changes",
        "ids": [&c2],
        "events": {"since": 0, "limit": 200}
    }));
    assert_eq!(r_one.code, 0, "{}", r_one.out);
    let evs_one = r_one.json["events"].as_array().unwrap();
    assert!(!evs_one.is_empty(), "{}", r_one.out);
    assert!(
        evs_one.iter().all(|e| e["change"] == c2.as_str()),
        "ids:[c2] must return only c2's events (no null/other): {}",
        r_one.out
    );

    // 3. `ids` with multiple changes (and `exclude` filter) -> only those changes' matching events, no center-level.
    let r_two = lab.request(json!({
        "op": "changes",
        "ids": [&c2, &c3],
        "events": {"since": 0, "limit": 200, "exclude": ["opened"]}
    }));
    assert_eq!(r_two.code, 0, "{}", r_two.out);
    let evs_two = r_two.json["events"].as_array().unwrap();
    assert!(
        evs_two.iter().any(|e| e["change"] == c2.as_str())
            && evs_two.iter().any(|e| e["change"] == c3.as_str()),
        "{}",
        r_two.out
    );
    assert!(
        evs_two.iter().all(
            |e| (e["change"] == c2.as_str() || e["change"] == c3.as_str()) && e["kind"] != "opened"
        ),
        "ids:[c2,c3] must return only c2/c3 non-opened events: {}",
        r_two.out
    );

    // 3b. Empty `ids` -> empty events.
    let r_empty = lab.request(json!({
        "op": "changes",
        "ids": [],
        "events": {"since": 0, "limit": 200}
    }));
    assert_eq!(r_empty.code, 0, "{}", r_empty.out);
    assert_eq!(r_empty.json["events"], json!([]), "{}", r_empty.out);

    // 4. `open: true` and `all: true` still include center-level (`change: null`) events.
    for scope in [json!({"open": true}), json!({"all": true})] {
        let mut req = json!({"op": "changes", "events": {"since": 0, "limit": 200}});
        for (k, v) in scope.as_object().unwrap() {
            req[k] = v.clone();
        }
        let r = lab.request(req);
        assert_eq!(r.code, 0, "{}", r.out);
        let evs = r.json["events"].as_array().unwrap();
        assert!(
            evs.iter().any(|e| e["change"].is_null()),
            "open/all must include center-level events: {}",
            r.out
        );
    }
}

#[test]
fn revert_uses_landed_commit_subject_line() {
    let lab = Lab::new("sf6-revert-subject");
    let repo = lab.repo();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.git(&w, &["add", "-A"]);
    let tree = lab.git(&w, &["write-tree"]);
    let base = lab.main();
    let change = "0123456789abcdef0123456789abcdef";
    let msg = format!("version subject\n\nAigit-Change: {change}\n");
    let ver = lab.git(&repo, &["commit-tree", &tree, "-p", &base, "-m", &msg]);

    // Publish with custom `changes.title`, land without `-m` -> landing subject is `version subject`.
    let pub_r = lab.request(json!({
        "op": "publish", "change": change, "commit": ver, "title": "custom change title"
    }));
    assert_eq!(pub_r.code, 0, "{}", pub_r.out);
    let enq = lab.request(json!({"op": "enqueue", "change": change, "version": ver}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    let landing1 = lab.main();
    let landing1_subj = lab.git(&repo, &["log", "-1", "--format=%s", &landing1]);
    assert_eq!(landing1_subj, "version subject");

    let rev1 = lab.request(json!({"op": "enqueue", "revert": landing1}));
    assert_eq!(rev1.code, 0, "{}", rev1.out);
    let rev1_subj = lab.git(&repo, &["log", "-1", "--format=%s", "refs/aigit/main"]);
    assert_eq!(
        rev1_subj,
        format!("撤回：{landing1_subj}"),
        "revert must match the landing commit's own subject line"
    );

    // Re-land with explicit landing `-m` -> revert must match that landing commit's subject too.
    let enq2 = lab.request(json!({
        "op": "enqueue", "change": change, "version": ver, "message": "explicit landing title"
    }));
    assert_eq!(enq2.code, 0, "{}", enq2.out);
    let landing2 = lab.main();
    let landing2_subj = lab.git(&repo, &["log", "-1", "--format=%s", &landing2]);
    assert_eq!(landing2_subj, "explicit landing title");

    let rev2 = lab.request(json!({"op": "enqueue", "revert": landing2}));
    assert_eq!(rev2.code, 0, "{}", rev2.out);
    let rev2_subj = lab.git(&repo, &["log", "-1", "--format=%s", "refs/aigit/main"]);
    assert_eq!(rev2_subj, "撤回：explicit landing title");
}

// 从 git 全量重算主干事实时，重新认出来的落地保留第一次记下的时间，不改成重算的时刻
// （复审 M-17）。
#[test]
fn full_rebuild_keeps_landing_times() {
    let lab = Lab::new("sf7-rebuild-times");
    let repo = lab.repo();
    crate::common::queued(&lab, "w1", 2, "one");
    lab.quiet(&repo, &["queue", "run"]);
    {
        crate::common::native_update_rows(&lab, 10, |value| {
            value["created"] = serde_json::json!(1234);
            true
        });
        crate::common::native_delete_key(
            &lab,
            crate::common::native_key(1, &[crate::common::NativeKeyPart::Text("trunk_main")]),
        );
    }
    lab.quiet(&repo, &["ls"]);
    let (rebuilt, times): (i64, String) = {
        let rebuilt = i64::from(
            crate::common::native_json(
                &lab,
                &crate::common::native_key(1, &[crate::common::NativeKeyPart::Text("trunk_main")]),
            )
            .is_some(),
        );
        let times = crate::common::native_json_rows(&lab, 10)
            .into_iter()
            .map(|(_, value)| value["created"].as_i64().unwrap().to_string())
            .collect::<Vec<_>>()
            .join(",");
        (rebuilt, times)
    };
    assert_eq!((rebuilt, times.as_str()), (1, "1234"));
}
