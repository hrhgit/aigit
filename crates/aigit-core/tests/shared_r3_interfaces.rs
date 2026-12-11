//! Tests for the four new multi-machine kernel interfaces (`close` `expect.landed`,
//! `changes` `with: ["landings"]` full list + `live`, `enqueue` `intent: "retry"`,
//! `publish` `reopen: true`) plus batch SQL check (`revfixrev` R37).
mod common;

use aigit_core::git::MAIN;
use aigit_core::request;
use aigit_core::store::Store;
use common::Repo;
use serde_json::{Value, json};
use std::fs;

fn req(store: &Store, mut body: Value) -> Value {
    body["protocol"] = json!(2);
    request::handle(store, &body).unwrap_or_else(|e| panic!("request {body} failed: {e:?}"))
}

fn req_err(store: &Store, mut body: Value) -> aigit_core::Error {
    body["protocol"] = json!(2);
    request::handle(store, &body).expect_err(&format!("expected error for {body}"))
}

fn commit_file(repo: &Repo, parent: &str, path: &str, content: &str, msg: &str) -> String {
    repo.git(&["checkout", "-q", "-f", "--detach", parent]);
    fs::write(repo.dir().join(path), content).unwrap();
    repo.git(&["add", path]);
    let tree = repo.git(&["write-tree"]);
    repo.git(&["commit-tree", &tree, "-p", parent, "-m", msg])
}

fn make_ver(repo: &Repo, base: &str, ch: &str, file: &str, body: &str) -> String {
    commit_file(
        repo,
        base,
        file,
        body,
        &format!("v {file}\n\nAigit-Change: {ch}\n"),
    )
}

fn init_store(name: &str) -> (Repo, Store, String) {
    let repo = Repo::new(name);
    let base = repo.commit("base");
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    (repo, store, base)
}

#[test]
fn close_expect_landed_false_blocks_known_and_pending_live_landings() {
    let (repo, store, c0) = init_store("if1-close-expect-landed");
    let ch = "11111111111111111111111111111111";
    let v1 = make_ver(&repo, &c0, ch, "a.txt", "a\n");
    let v2 = make_ver(&repo, &c0, ch, "b.txt", "b\n");
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));

    // `expect.landed: true` is invalid usage.
    let u = req_err(
        &store,
        json!({"op": "close", "change": ch, "expect": {"landed": true}}),
    );
    assert_eq!(u.code, "usage", "{u:?}");

    // Live known landing -> close with expect.landed=false fails with `changed` (`data.landed=true`).
    let l1 = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    let e1 = req_err(
        &store,
        json!({"op": "close", "change": ch, "expect": {"landed": false}}),
    );
    assert_eq!(e1.code, "changed", "{e1:?}");
    assert_eq!(e1.data["landed"], true, "{e1:?}");

    // Revert L1, add a PENDING landing L2 (v2 unpublished) -> MUST STILL refuse!
    req(&store, json!({"op": "enqueue", "revert": l1}));
    let cur = store.git.ref_commit(MAIN).unwrap().unwrap();
    let l2 = commit_file(
        &repo,
        &cur,
        "b.txt",
        "b\n",
        &format!("pending\n\nAigit-Change: {ch}\nAigit-Version: {v2}\n"),
    );
    req(
        &store,
        json!({"op": "advance", "commit": l2, "shared": true}),
    );
    let e2 = req_err(
        &store,
        json!({"op": "close", "change": ch, "expect": {"landed": false, "queued": false}}),
    );
    assert_eq!(
        e2.code, "changed",
        "pending live landing must block close: {e2:?}"
    );
    assert_eq!(e2.data["landed"], true, "{e2:?}");

    // Revert pending L2 -> now no live landings -> close succeeds!
    req(&store, json!({"op": "enqueue", "revert": l2}));
    let closed = req(
        &store,
        json!({"op": "close", "change": ch, "reason": "abandoned", "expect": {"landed": false, "queued": false}}),
    );
    assert_eq!(closed["state"], "closed", "{closed}");
    assert_eq!(closed["close_reason"], "abandoned", "{closed}");
}

#[test]
fn changes_landings_lists_all_commits_including_same_step_duplicate_and_pending() {
    let (repo, store, c0) = init_store("if2-changes-landings-all");
    let ch = "22222222222222222222222222222222";
    let v1 = make_ver(&repo, &c0, ch, "a.txt", "v1\n");
    let v2 = make_ver(&repo, &c0, ch, "b.txt", "v2\n");
    let v3_pending = make_ver(&repo, &c0, ch, "c.txt", "v3\n");
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    req(&store, json!({"op": "publish", "change": ch, "commit": v2}));

    // 1. Same-step canceled landing (L_cancel + R_cancel in one advance — F14 topology B).
    let l_cancel = commit_file(
        &repo,
        &c0,
        "a.txt",
        "v1\n",
        &format!("l_cancel\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
    );
    let r_cancel = commit_file(
        &repo,
        &l_cancel,
        "a.txt",
        "",
        &format!("r_cancel\n\nAigit-Revert: {l_cancel}\n"),
    );
    // 2. Duplicate landings of v2 (L2a, L2b).
    let l2a = commit_file(
        &repo,
        &r_cancel,
        "b.txt",
        "v2\n",
        &format!("l2a\n\nAigit-Change: {ch}\nAigit-Version: {v2}\n"),
    );
    let l2b = commit_file(
        &repo,
        &l2a,
        "b.txt",
        "v2\n",
        &format!("l2b\n\nAigit-Change: {ch}\nAigit-Version: {v2}\n"),
    );
    // 3. Pending landing of unpublished v3.
    let l_pend = commit_file(
        &repo,
        &l2b,
        "c.txt",
        "v3\n",
        &format!("l_pend\n\nAigit-Change: {ch}\nAigit-Version: {v3_pending}\n"),
    );
    req(
        &store,
        json!({"op": "advance", "commit": l_pend, "shared": true}),
    );

    let view = req(
        &store,
        json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
    );
    let landings = view["changes"][0]["landings"].as_array().unwrap();
    assert_eq!(
        landings.len(),
        4,
        "must list all 4 trunk landings: {landings:?}"
    );

    assert_eq!(landings[0]["main_commit"], l_cancel);
    assert_eq!(landings[0]["live"], false);
    assert_eq!(landings[0]["reverted"], r_cancel);

    assert_eq!(landings[1]["main_commit"], l2a);
    assert_eq!(landings[1]["live"], true);
    assert!(landings[1]["reverted"].is_null());

    assert_eq!(landings[2]["main_commit"], l2b);
    assert_eq!(landings[2]["live"], true);
    assert!(landings[2]["reverted"].is_null());

    assert_eq!(landings[3]["main_commit"], l_pend);
    assert_eq!(landings[3]["version"], v3_pending);
    assert_eq!(landings[3]["live"], true);
    assert!(landings[3]["reverted"].is_null());
    assert!(landings[3]["head"].is_null());
}

#[test]
fn enqueue_revert_and_rollback_support_optional_intent_retry() {
    let (repo, store, c0) = init_store("if3-enqueue-intent");
    let ch1 = "33333333333333333333333333333333";
    let ch2 = "44444444444444444444444444444444";
    let v1 = make_ver(&repo, &c0, ch1, "a.txt", "a\n");
    let v2 = make_ver(&repo, &c0, ch2, "b.txt", "b\n");
    req(
        &store,
        json!({"op": "publish", "change": ch1, "commit": v1}),
    );
    req(
        &store,
        json!({"op": "publish", "change": ch2, "commit": v2}),
    );

    // `intent` rejected on land mode and for unknown values.
    assert_eq!(
        req_err(
            &store,
            json!({"op": "enqueue", "change": ch1, "version": v1, "intent": "retry"})
        )
        .code,
        "usage"
    );

    let l1 = req(
        &store,
        json!({"op": "enqueue", "change": ch1, "version": v1}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        req_err(
            &store,
            json!({"op": "enqueue", "revert": l1, "intent": "nope"})
        )
        .code,
        "usage"
    );

    // Revert WITH intent="retry"
    let r1 = req(
        &store,
        json!({"op": "enqueue", "revert": l1, "intent": "retry"}),
    );
    assert_eq!(r1["state"], "landed", "{r1}");
    assert_eq!(r1["intent"], "retry", "{r1}");
    let r1_sha = r1["candidate"].as_str().unwrap();
    let r1_msg = repo.git(&["log", "-1", "--format=%B", r1_sha]);
    assert!(r1_msg.contains("Aigit-Intent: retry"), "{r1_msg}");

    let v_ch1 = req(
        &store,
        json!({"op": "changes", "ids": [ch1], "with": ["landings"]}),
    );
    assert_eq!(v_ch1["changes"][0]["landings"][0]["reverted"], r1_sha);
    assert_eq!(
        v_ch1["changes"][0]["landings"][0]["reverted_intent"],
        "retry"
    );
    assert_eq!(v_ch1["changes"][0]["landings"][0]["live"], false);

    let evs = req(
        &store,
        json!({"op": "events", "since": 0, "kinds": ["reverted"]}),
    );
    assert_eq!(evs["events"][0]["data"]["intent"], "retry", "{evs}");

    // Rollback WITH intent="retry"
    let before_l2 = store.git.ref_commit(MAIN).unwrap().unwrap();
    let l2 = req(
        &store,
        json!({"op": "enqueue", "change": ch2, "version": v2}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    let rb = req(
        &store,
        json!({"op": "enqueue", "to": before_l2, "expect": {"main": l2}, "intent": "retry"}),
    );
    assert_eq!(rb["state"], "landed", "{rb}");
    assert_eq!(rb["intent"], "retry", "{rb}");
    let rb_sha = rb["candidate"].as_str().unwrap();
    let rb_msg = repo.git(&["log", "-1", "--format=%B", rb_sha]);
    assert!(rb_msg.contains("Aigit-Intent: retry"), "{rb_msg}");

    let v_ch2 = req(
        &store,
        json!({"op": "changes", "ids": [ch2], "with": ["landings"]}),
    );
    assert_eq!(v_ch2["changes"][0]["landings"][0]["reverted"], rb_sha);
    assert_eq!(
        v_ch2["changes"][0]["landings"][0]["reverted_intent"],
        "retry"
    );

    let evs2 = req(
        &store,
        json!({"op": "events", "since": 0, "kinds": ["reverted"]}),
    );
    assert_eq!(evs2["events"][1]["data"]["intent"], "retry", "{evs2}");

    // Without intent: no `intent` / `reverted_intent` keys emitted!
    let l1_again = req(
        &store,
        json!({"op": "enqueue", "change": ch1, "version": v1}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    let r_plain = req(&store, json!({"op": "enqueue", "revert": l1_again}));
    assert!(r_plain.get("intent").is_none(), "{r_plain}");
    let v_ch1_b = req(
        &store,
        json!({"op": "changes", "ids": [ch1], "with": ["landings"]}),
    );
    let second = &v_ch1_b["changes"][0]["landings"][1];
    assert!(second.get("reverted_intent").is_none(), "{second}");
    let evs3 = req(
        &store,
        json!({"op": "events", "since": 0, "kinds": ["reverted"]}),
    );
    assert!(evs3["events"][2]["data"].get("intent").is_none(), "{evs3}");
}

#[test]
fn publish_reopen_true_reopens_closed_change_for_new_and_idempotent_versions() {
    let (repo, store, c0) = init_store("if4-publish-reopen");
    let ch = "55555555555555555555555555555555";
    let ch_other = "66666666666666666666666666666666";
    let v1 = make_ver(&repo, &c0, ch, "f.txt", "one\n");
    let v2 = make_ver(&repo, &c0, ch, "f.txt", "two\n");
    let v_other = make_ver(&repo, &c0, ch_other, "f.txt", "conflict\n");
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    req(
        &store,
        json!({"op": "publish", "change": ch_other, "commit": v_other}),
    );
    req(
        &store,
        json!({"op": "close", "change": ch, "reason": "abandoned"}),
    );

    // Without reopen -> `closed`
    assert_eq!(
        req_err(&store, json!({"op": "publish", "change": ch, "commit": v1})).code,
        "closed"
    );
    assert_eq!(
        req_err(
            &store,
            json!({"op": "publish", "change": ch, "commit": v2, "reopen": false})
        )
        .code,
        "closed"
    );

    // Mismatched `expect.latest` with `reopen: true` -> fails `changed` and keeps change CLOSED!
    let e_exp = req_err(
        &store,
        json!({"op": "publish", "change": ch, "commit": v2, "reopen": true, "expect": {"latest": null}}),
    );
    assert_eq!(e_exp.code, "changed", "{e_exp:?}");
    assert_eq!(
        req(&store, json!({"op": "changes", "ids": [ch]}))["changes"][0]["state"],
        "closed"
    );

    // Idempotent repeat of existing v1 with `reopen: true` -> reopens (`added: false`) & refreshes conflicts!
    let r_idem = req(
        &store,
        json!({"op": "publish", "change": ch, "commit": v1, "reopen": true}),
    );
    assert_eq!(r_idem["added"], false, "{r_idem}");
    assert_eq!(r_idem["state"], "open", "{r_idem}");
    assert!(r_idem["closed"].is_null(), "{r_idem}");
    assert!(r_idem["close_reason"].is_null(), "{r_idem}");
    assert!(r_idem["conflict_count"].as_i64().unwrap() > 0, "{r_idem}");

    // Close again, then publish NEW version v2 with `reopen: true` -> reopens (`added: true`)!
    req(
        &store,
        json!({"op": "close", "change": ch, "reason": "done"}),
    );
    let r_new = req(
        &store,
        json!({"op": "publish", "change": ch, "commit": v2, "reopen": true}),
    );
    assert_eq!(r_new["added"], true, "{r_new}");
    assert_eq!(r_new["state"], "open", "{r_new}");
    assert_eq!(r_new["latest"]["commit"], v2, "{r_new}");
    assert!(r_new["conflict_count"].as_i64().unwrap() > 0, "{r_new}");
}
