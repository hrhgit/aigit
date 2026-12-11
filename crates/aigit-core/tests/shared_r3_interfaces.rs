//! `changes` `with: ["landings"]` on known versions, and the four interfaces
//! removed with format 3 (`close` `expect.landed`, `changes` `all_landings`,
//! `enqueue` `intent`, `publish` `reopen`) being refused.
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
fn changes_landings_lists_known_commits_without_same_step_cancel_or_pending() {
    let (repo, store, c0) = init_store("if2-changes-landings-known");
    let ch = "22222222222222222222222222222222";
    let v1 = make_ver(&repo, &c0, ch, "a.txt", "v1\n");
    let v2 = make_ver(&repo, &c0, ch, "b.txt", "v2\n");
    let v3_pending = make_ver(&repo, &c0, ch, "c.txt", "v3\n");
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    req(&store, json!({"op": "publish", "change": ch, "commit": v2}));

    let (merged, _l_cancel, _r_cancel) = canceled_merge(&repo, &c0, ch, &v1);
    // Duplicate landings of v2 (L2a, L2b), then a pending landing of unpublished v3.
    let l2a = commit_file(
        &repo,
        &merged,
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
        json!({"op":"changes", "ids":[ch], "with":["landings"]}),
    );
    let landings = view["changes"][0]["landings"].as_array().unwrap();
    let known: Vec<_> = landings.iter().map(|r| &r["main_commit"]).collect();
    assert_eq!(known, [&l2a, &l2b], "{landings:?}");
    for row in landings {
        assert_eq!(row["version"], v2);
        assert_eq!(row["live"], true);
        assert!(row["reverted"].is_null());
    }

    // Publishing the pending version brings its landing into the list.
    req(
        &store,
        json!({"op": "publish", "change": ch, "commit": v3_pending}),
    );
    let view = req(
        &store,
        json!({"op":"changes", "ids":[ch], "with":["landings"]}),
    );
    let landings = view["changes"][0]["landings"].as_array().unwrap();
    assert_eq!(landings.len(), 3, "{landings:?}");
    assert_eq!(landings[2]["main_commit"], l_pend);
    assert_eq!(landings[2]["version"], v3_pending);
}

/// `close` `expect.landed`, `changes` `all_landings`, `enqueue` `intent` and
/// `publish` `reopen` had no caller and were removed with format 3; writing
/// them is refused rather than ignored.
#[test]
fn removed_interfaces_are_refused() {
    let (repo, store, c0) = init_store("if2-removed");
    let ch = "33333333333333333333333333333333";
    let v1 = make_ver(&repo, &c0, ch, "a.txt", "v1\n");
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    let landed = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    );
    let main = repo.git(&["rev-parse", MAIN]);
    for body in [
        json!({"op": "close", "change": ch, "expect": {"landed": false}}),
        json!({"op": "changes", "ids": [ch], "with": ["all_landings"]}),
        json!({"op": "enqueue", "revert": landed["candidate"], "intent": "retry"}),
        json!({"op": "enqueue", "to": c0, "expect": {"main": main}, "intent": "retry"}),
        json!({"op": "publish", "change": ch, "commit": v1, "reopen": true}),
    ] {
        assert_eq!(req_err(&store, body.clone()).code, "usage", "{body}");
    }
}

fn canceled_merge(repo: &Repo, c0: &str, ch: &str, v1: &str) -> (String, String, String) {
    // 1. Same-step canceled landing (L_cancel + R_cancel in one advance — F14 topology B).
    let l_cancel = commit_file(
        repo,
        c0,
        "a.txt",
        "v1\n",
        &format!("l_cancel\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
    );
    let r_cancel = commit_file(
        repo,
        &l_cancel,
        "a.txt",
        "",
        &format!("r_cancel\n\nAigit-Revert: {l_cancel}\n"),
    );
    // L and R arrive through the *second* parent of a single first-parent step.
    let tree = repo.git(&["rev-parse", &format!("{r_cancel}^{{tree}}")]);
    let merged = repo.git(&[
        "commit-tree",
        &tree,
        "-p",
        c0,
        "-p",
        &r_cancel,
        "-m",
        "merge",
    ]);
    (merged, l_cancel, r_cancel)
}
