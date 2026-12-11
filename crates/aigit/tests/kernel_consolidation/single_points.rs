//! Regression tests for kernel consolidation Sections 4–5 (unified entry endings,
//! active-only landing settlement, and single-point fixes).
use crate::common::{Lab, MAIN, helper_version};
use crate::{commit_on, open_db};
use serde_json::json;

#[test]
fn close_emits_canceled_event_and_clears_candidate_on_cancel_close_and_reject() {
    let lab = Lab::new("s4-end-entry");
    lab.git(&lab.repo(), &["config", "--add", "aigit.preLand", "gate"]);

    // 1. `close` on a change with an active `land` entry emits `canceled` and clears candidate.
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "close-me");
    let e1_json = lab.quiet(&w1, &["land", "--no-wait"])["entry"].clone();
    let e1 = e1_json["entry"].as_i64().unwrap();
    let v1 = e1_json["version"].as_str().unwrap().to_string();
    let c1 = lab.change(&w1);
    let closed = lab.request(json!({"op": "close", "change": c1}));
    assert_eq!(closed.code, 0, "{}", closed.out);

    let evs = lab.request(json!({"op": "events", "since": 0, "kinds": ["canceled"]}));
    let ev1 = evs.json["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["data"]["entry"] == e1)
        .unwrap_or_else(|| panic!("close must emit canceled event: {}", evs.out));
    assert_eq!(ev1["change"], c1);
    assert_eq!(ev1["data"]["kind"], "land");
    assert_eq!(ev1["data"]["version"], v1);
    assert_eq!(ev1["data"]["reason"], "closed");
    assert!(lab.entry(e1)["candidate"].is_null());

    // 2. `cancel` emits unified `canceled` fields and clears candidate.
    let w2 = lab.connect("w2");
    lab.write(&w2, "g.txt", "cancel-me\n");
    let e2_json = lab.quiet(&w2, &["land", "--no-wait"])["entry"].clone();
    let e2 = e2_json["entry"].as_i64().unwrap();
    let v2 = e2_json["version"].as_str().unwrap().to_string();
    let canceled = lab.request(json!({"op": "cancel", "entry": e2}));
    assert_eq!(canceled.code, 0, "{}", canceled.out);
    assert!(canceled.json["candidate"].is_null(), "{}", canceled.out);

    let evs2 = lab.request(json!({"op": "events", "since": 0, "kinds": ["canceled"]}));
    let ev2 = evs2.json["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["data"]["entry"] == e2)
        .unwrap();
    assert_eq!(ev2["data"]["kind"], "land");
    assert_eq!(ev2["data"]["version"], v2);
    assert_eq!(ev2["data"]["reason"], "canceled");

    // 3. `rejected/hook` clears `candidate` column and preserves candidate SHA in `detail.candidate`.
    let w3 = lab.connect("w3");
    lab.write(&w3, "h.txt", "reject-me\n");
    let e3_json = lab.quiet(&w3, &["land", "--no-wait"])["entry"].clone();
    let e3 = e3_json["entry"].as_i64().unwrap();
    let cand3 = e3_json["candidate"].as_str().unwrap().to_string();
    let rej = lab.request(json!({
        "op": "verdict", "by": "gate", "commit": cand3, "decision": "fail", "message": "bad"
    }));
    assert_eq!(rej.code, 0, "{}", rej.out);
    let after3 = lab.entry(e3);
    assert_eq!(after3["state"], "rejected", "{after3}");
    assert!(
        after3["candidate"].is_null(),
        "rejected must clear candidate column: {after3}"
    );
    assert_eq!(after3["detail"]["candidate"], cand3, "{after3}");
}

#[test]
fn canceled_or_rejected_candidate_pushed_externally_stays_ended_not_landed() {
    let lab = Lab::new("s4-no-resurrect");
    lab.git(&lab.repo(), &["config", "--add", "aigit.preLand", "gate"]);

    // Entry 1: canceled, then its former candidate is put on `refs/aigit/main` externally.
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "canceled-cand");
    let e1_json = lab.quiet(&w1, &["land", "--no-wait"])["entry"].clone();
    let e1 = e1_json["entry"].as_i64().unwrap();
    let cand1 = e1_json["candidate"].as_str().unwrap().to_string();
    let m0 = lab.main();
    assert_eq!(lab.request(json!({"op": "cancel", "entry": e1})).code, 0);

    lab.git(&lab.repo(), &["update-ref", MAIN, &cand1, &m0]);
    let after1 = lab.entry(e1);
    assert_eq!(
        after1["state"], "canceled",
        "canceled entry must stay canceled when its former candidate is pushed externally: {after1}"
    );
    let evs = lab.request(json!({"op": "events", "since": 0, "kinds": ["landed"]}));
    let landed_ev = evs.json["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["data"]["main"] == cand1)
        .expect("external landing must still be recorded");
    assert!(landed_ev["data"]["entry"].is_null(), "{landed_ev}");

    // Entry 2: rejected/hook, then its former candidate is put on `refs/aigit/main` externally.
    let w2 = lab.connect("w2");
    lab.set_line(&w2, "g.txt", 1, "rejected-cand");
    let e2_json = lab.quiet(&w2, &["land", "--no-wait"])["entry"].clone();
    let e2 = e2_json["entry"].as_i64().unwrap();
    let cand2 = e2_json["candidate"].as_str().unwrap().to_string();
    assert_eq!(
        lab.request(json!({
            "op": "verdict", "by": "gate", "commit": cand2, "decision": "fail", "message": "no"
        }))
        .code,
        0
    );
    lab.git(&lab.repo(), &["update-ref", MAIN, &cand2, &cand1]);
    let after2 = lab.entry(e2);
    assert_eq!(
        after2["state"], "rejected",
        "rejected entry must stay rejected when its former candidate is pushed externally: {after2}"
    );
}

#[test]
fn missing_last_main_triggers_full_reread_and_missing_merge_rules_marks_stale() {
    let lab = Lab::new("s5-missing-meta");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "landed");
    lab.quiet(&w1, &["land"]);
    let landed_main = lab.main();

    // 1. Delete `meta['last_main']` and the trunk facts: next request must full-reread and restore them.
    let db = open_db(&lab);
    db.execute("DELETE FROM meta WHERE key='last_main'", [])
        .unwrap();
    db.execute("DELETE FROM trunk_landings", []).unwrap();
    drop(db);
    let m = lab.request(json!({"op": "main"}));
    assert_eq!(m.code, 0, "{}", m.out);
    assert_eq!(m.json["main"], landed_main);
    let db = open_db(&lab);
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM trunk_landings WHERE main_commit=?1",
            [&landed_main],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        count, 1,
        "missing last_main must trigger full re-read restoring trunk_landings"
    );
    drop(db);

    // 2. Delete `meta['merge_rules']` and switch merge rule to `merge=ours` to resolve a conflict.
    let (wa, wb) = (lab.connect("wa"), lab.connect("wb"));
    lab.set_line(&wa, "f.txt", 3, "a-line");
    lab.quiet(&wa, &["publish"]);
    lab.set_line(&wb, "f.txt", 3, "b-line");
    lab.quiet(&wb, &["publish"]);
    let ca = lab.change(&wa);
    let before = lab.request(json!({"op": "changes", "ids": [ca], "with": ["conflicts"]}));
    assert_eq!(
        before.json["changes"][0]["conflicts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let db = open_db(&lab);
    db.execute("DELETE FROM meta WHERE key='merge_rules'", [])
        .unwrap();
    drop(db);
    lab.git(&lab.repo(), &["config", "merge.keepours.driver", "true"]);
    std::fs::write(
        lab.repo().join(".git/info/attributes"),
        "f.txt merge=keepours\n",
    )
    .unwrap();

    let after = lab.request(json!({"op": "changes", "ids": [ca], "with": ["conflicts"]}));
    assert_eq!(
        after.json["changes"][0]["conflicts"],
        json!([]),
        "missing merge_rules must mark conflicts stale and recompute under new rule: {}",
        after.out
    );
}

#[test]
fn rollback_rejects_upto_off_first_parent_chain() {
    let lab = Lab::new("s5-rollback-fp");
    let m0 = lab.main();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.quiet(&w1, &["land"]);
    let m1 = lab.main();

    lab.git(&lab.repo(), &["config", "--add", "aigit.preLand", "gate"]);
    let rb = lab.request(json!({
        "op": "enqueue", "to": m0, "expect": {"main": m1}
    }));
    assert_eq!(rb.code, 0, "{}", rb.out);
    let id = rb.json["entry"].as_i64().unwrap();

    // Rewrite `refs/aigit/main` to a merge commit whose 1st parent is `m0` and 2nd parent is `m1`:
    // `m1` is still an ancestor (`is_ancestor == true`), but NO LONGER on first-parent line!
    let merged = commit_on(&lab, &[&m0, &m1], "side.txt", "s\n", "merge side");
    lab.git(&lab.repo(), &["update-ref", MAIN, &merged, &m1]);

    let entry = lab.entry(id);
    assert_eq!(
        entry["state"], "rejected",
        "rollback off first-parent must reject: {entry}"
    );
    assert_eq!(entry["reason"], "missing", "{entry}");
}

#[test]
fn external_landing_without_queue_row_formats_main_as_first_parent_and_keeps_who() {
    let lab = Lab::new("s5-ext-landing");
    let m0 = lab.main();
    let change = "abcdef0123456789abcdef0123456789";
    let ver = helper_version(&lab, change, &m0, &m0, "ext.txt", "hello\n");
    assert_eq!(
        lab.request(json!({"op": "publish", "change": change, "commit": ver}))
            .code,
        0
    );

    // Put a landing commit for `(change, ver)` directly on `refs/aigit/main` without queueing.
    let msg = format!("external land\n\nAigit-Change: {change}\nAigit-Version: {ver}\n");
    let tree = lab.git(&lab.repo(), &["rev-parse", &format!("{ver}^{{tree}}")]);
    let ext = lab.git(
        &lab.repo(),
        &[
            "-c",
            "user.name=Alice",
            "-c",
            "user.email=alice@example.com",
            "commit-tree",
            &tree,
            "-p",
            &m0,
            "-m",
            &msg,
        ],
    );
    lab.git(&lab.repo(), &["update-ref", MAIN, &ext, &m0]);

    let r = lab.request(json!({"op": "enqueue", "change": change, "version": ver}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["state"], "landed", "{}", r.out);
    assert!(r.json["entry"].is_null(), "{}", r.out);
    assert_eq!(r.json["candidate"], ext, "{}", r.out);
    assert_eq!(
        r.json["main"], m0,
        "external landing `main` must be first parent before landing, not landing commit itself: {}",
        r.out
    );
    assert_eq!(
        r.json["who"]["name"], "Alice",
        "external landing `who` must come from trunk_landings: {}",
        r.out
    );
}

#[test]
fn pre_land_hook_always_writes_by_pre_land_in_detail_and_events() {
    let lab = Lab::new("s5-by-pre-land");
    let flag = lab.root.join("deny-now");
    lab.hook(&format!(
        "cat > /dev/null\n\
         if [ -e '{}' ]; then echo '{{\"decision\":\"deny\",\"reason\":\"nope\"}}'; \
         else echo '{{\"decision\":\"pending\",\"reason\":\"wait\"}}'; fi\n",
        flag.display()
    ));
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let id = lab.quiet(&w, &["land", "--no-wait"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);

    let waits = lab.request(json!({"op": "events", "since": 0, "kinds": ["waiting"]}));
    let w_ev = waits.json["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["data"]["entry"] == id)
        .expect("waiting event");
    assert_eq!(w_ev["data"]["by"], "pre-land", "{w_ev}");

    std::fs::write(&flag, "").unwrap();
    lab.quiet(&lab.repo(), &["queue", "retry", &id.to_string()]);
    lab.quiet(&lab.repo(), &["queue", "run"]);

    let raw = lab.request(json!({"op": "queue", "entry": id}));
    assert_eq!(
        raw.json["entries"][0]["detail"]["by"], "pre-land",
        "{}",
        raw.out
    );
    let rejs = lab.request(json!({"op": "events", "since": 0, "kinds": ["rejected"]}));
    let r_ev = rejs.json["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["data"]["entry"] == id)
        .expect("rejected event");
    assert_eq!(r_ev["data"]["detail"]["by"], "pre-land", "{r_ev}");
}

#[test]
fn advance_outside_only_and_reconcile_share_trailer_parser() {
    let lab = Lab::new("s5-trailers");
    let m0 = lab.main();
    // Single partial trailer (`Aigit-Change` alone) is refused by `advance` as `landing_outside`.
    let partial = commit_on(
        &lab,
        &[&m0],
        "p.txt",
        "p\n",
        "partial\n\nAigit-Change: 0123456789abcdef0123456789abcdef\n",
    );
    let adv = lab.request(json!({"op": "advance", "commit": partial}));
    assert_eq!(adv.json["error"], "landing_outside", "{}", adv.out);

    // Same commit placed externally directly on `refs/aigit/main` is treated as external commit by reconcile.
    lab.git(&lab.repo(), &["update-ref", MAIN, &partial, &m0]);
    let m = lab.request(json!({"op": "main"}));
    assert_eq!(m.json["main"], partial);
    let db = open_db(&lab);
    let landings: i64 = db
        .query_row("SELECT COUNT(*) FROM trunk_landings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(landings, 0);
}
