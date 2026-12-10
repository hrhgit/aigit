//! Contract tests for encapsulated `Store` metadata/lock APIs.
mod common;

use aigit_core::git::MAIN;
use aigit_core::platform::{lock_at, try_take};
use aigit_core::request;
use aigit_core::store::Store;
use common::Repo;
use rusqlite::Connection;
use serde_json::json;
use std::fs;

fn publish_version(store: &Store, change: &str, tree: &str, base: &str, title: &str) -> String {
    let msg = format!("{title}\n\nAigit-Change: {change}\n");
    let commit = store
        .git
        .commit_tree(tree, &[base], &msg, &store.git.ident(), 1_700_000_000)
        .unwrap();
    let res = request::handle(
        store,
        &json!({"protocol": 2, "op": "publish", "change": change, "commit": commit}),
    )
    .unwrap();
    assert_eq!(res["added"], json!(true), "publish failed: {res}");
    commit
}

#[test]
fn try_take_lock_contract() {
    let repo = Repo::new("store-try-take-lock");
    let _ = repo.commit("base");
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();

    // `lock_at` + `try_take` returns Ok(false) on contention, never swallows other errors.
    let path = store.dir.join("unit.lock");
    let first = lock_at(&path).unwrap();
    assert!(try_take(&first).unwrap());
    let second = lock_at(&path).unwrap();
    assert!(!try_take(&second).unwrap());
    drop(first);
    assert!(try_take(&second).unwrap());
}

#[test]
fn same_batch_reverted_landing_does_not_mark_its_candidate_entry_landed() {
    let repo = Repo::new("reverted-candidate-same-batch");
    let base = repo.commit("base");
    let base_tree = repo.git(&["rev-parse", &format!("{base}^{{tree}}")]);
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    let hook = store.dir.join("hooks").join("pre-land");
    fs::write(
        &hook,
        "#!/bin/sh\ncat > /dev/null\nprintf '{\"decision\":\"pending\",\"reason\":\"hold\"}\\n'\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let change = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let tree1 = {
        fs::write(repo.dir().join("a.txt"), "from-a\n").unwrap();
        repo.git(&["add", "a.txt"]);
        repo.git(&["write-tree"])
    };
    let v1 = publish_version(&store, change, &tree1, &base, "add a");
    let enq = request::handle(
        &store,
        &json!({"protocol": 2, "op": "enqueue", "change": change, "version": v1}),
    )
    .unwrap();
    let entry_id = enq["entry"].as_i64().unwrap();
    let cand = enq["candidate"]
        .as_str()
        .expect("enqueue with required check should build candidate")
        .to_string();

    // A pending verdict leaves the entry in `waiting` without advancing `refs/aigit/main`.
    request::handle(
        &store,
        &json!({
            "protocol": 2,
            "op": "verdict",
            "by": "pre-land",
            "commit": cand,
            "decision": "pending",
            "message": "hold",
        }),
    )
    .unwrap();
    let waiting = request::handle(
        &store,
        &json!({"protocol": 2, "op": "queue", "entry": entry_id}),
    )
    .unwrap()["entries"][0]
        .clone();
    assert_eq!(waiting["state"], "waiting", "{waiting}");
    assert_eq!(
        store.git.ref_commit(MAIN).unwrap().as_deref(),
        Some(base.as_str())
    );

    // Advance main in a single batch to `[cand, r1]` where `r1` reverts `cand`.
    let revert_msg = format!("revert a\n\nAigit-Revert: {cand}\n");
    let r1 = store
        .git
        .commit_tree(
            &base_tree,
            &[&cand],
            &revert_msg,
            &store.git.ident(),
            1_700_000_010,
        )
        .unwrap();
    assert!(
        store
            .git
            .update_ref(MAIN, &r1, Some(&base), None)
            .unwrap()
            .is_at_target()
    );
    assert_eq!(
        request::handle(
            &store,
            &json!({"protocol": 2, "op": "main", "on_disk": true})
        )
        .unwrap()["main"],
        r1
    );

    let after = request::handle(
        &store,
        &json!({"protocol": 2, "op": "queue", "entry": entry_id}),
    )
    .unwrap()["entries"][0]
        .clone();
    assert_eq!(
        after["state"], "queued",
        "same-batch reverted landing must not mark its candidate entry landed (rebuilt on r1): {after}"
    );
    assert_eq!(after["main"], r1.as_str(), "{after}");
    assert_ne!(after["candidate"], cand.as_str(), "{after}");
    let shown = request::handle(
        &store,
        &json!({"protocol": 2, "op": "changes", "ids": [change], "with": ["landings"]}),
    )
    .unwrap();
    let item = &shown["changes"][0];
    assert_eq!(item["landings"][0]["main_commit"], cand.as_str(), "{shown}");
    assert_eq!(item["landings"][0]["reverted"], r1.as_str(), "{shown}");
}

#[test]
fn reconcile_cache_short_circuits_until_main_moves_or_cleared() {
    let repo = Repo::new("reconcile-cache");
    let _ = repo.commit("base");
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    let main_of = || {
        request::handle(
            &store,
            &json!({"protocol": 2, "op": "main", "on_disk": true}),
        )
        .unwrap()["main"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let m0 = main_of();
    assert_eq!(main_of(), m0);

    // Move `refs/aigit/main` externally: cache misses immediately and reconciles to `m1`.
    let tree = store.git.tree_of(&m0).unwrap();
    let m1 = store
        .git
        .commit_tree(&tree, &[&m0], "next\n", &store.git.ident(), 1_700_000_020)
        .unwrap();
    assert!(
        store
            .git
            .update_ref(MAIN, &m1, Some(&m0), None)
            .unwrap()
            .is_at_target()
    );
    assert_eq!(main_of(), m1);
    let db = Connection::open(store.dir.join("state.db")).unwrap();
    let last_main: String = db
        .query_row("SELECT value FROM meta WHERE key='last_main'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(last_main, m1);

    // Explicit invalidation (e.g. `request --stream` between lines) forces fresh check.
    store.done();
    assert_eq!(main_of(), m1);
}

#[test]
fn attached_origins_and_closed_idempotent_publish() {
    let repo_a = Repo::new("center-a-attached");
    let _ = repo_a.commit("base");
    let store_a = Store::init(&repo_a.dir().join(".git"), &repo_a.dir(), Some("main")).unwrap();

    // Publish one change with `dir` in center A, then verify `attached_on`, `attached_to`, `changes`.
    let main_info = request::handle(
        &store_a,
        &json!({"protocol": 2, "op": "main", "on_disk": true}),
    )
    .unwrap();
    let base_a = main_info["main"].as_str().unwrap().to_string();
    let machine_a = main_info["machine"].as_str().unwrap().to_string();
    let tree_a = store_a.git.tree_of(&base_a).unwrap();
    let c1 = "aaaa1111bbbb2222cccc3333dddd4444";
    let v1 = store_a
        .git
        .commit_tree(
            &tree_a,
            &[&base_a],
            &format!("t1\n\nAigit-Change: {c1}\n"),
            &store_a.git.ident(),
            1_700_000_030,
        )
        .unwrap();
    let dir_obj =
        json!({"machine": machine_a, "path": "/wt/a", "git_dir": "worktrees/a", "id": "da"});
    request::handle(
        &store_a,
        &json!({"protocol": 2, "op": "publish", "change": c1, "commit": v1, "dir": dir_obj}),
    )
    .unwrap();
    let state_of = || {
        request::handle(
            &store_a,
            &json!({"protocol": 2, "op": "changes", "ids": [c1], "on_disk": true}),
        )
        .unwrap()["changes"][0]["state"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(state_of(), "open");
    let attached_da = || {
        request::handle(
            &store_a,
            &json!({
                "protocol": 2, "op": "changes",
                "attached": true, "dir_id": "da", "with": ["dir"], "on_disk": true,
            }),
        )
        .unwrap()["changes"]
            .as_array()
            .unwrap()
            .clone()
    };
    let attached_all = || {
        request::handle(
            &store_a,
            &json!({"protocol": 2, "op": "changes", "attached": true, "with": ["dir"], "on_disk": true}),
        )
        .unwrap()["changes"]
            .as_array()
            .unwrap()
            .clone()
    };
    let da_open = attached_da();
    assert_eq!(da_open.len(), 1);
    assert_eq!(da_open[0]["id"], c1);
    assert_eq!(da_open[0]["dir"]["attached"], true);
    assert_eq!(attached_all().len(), 1);

    // Closing detaches; idempotent republish on closed rejects with `closed` and never re-attaches.
    request::handle(
        &store_a,
        &json!({"protocol": 2, "op": "close", "change": c1, "reason": "done"}),
    )
    .unwrap();
    assert_eq!(state_of(), "closed");
    assert!(attached_da().is_empty());
    let closed_dir = request::handle(
        &store_a,
        &json!({"protocol": 2, "op": "changes", "ids": [c1], "with": ["dir"], "on_disk": true}),
    )
    .unwrap();
    assert_eq!(closed_dir["changes"][0]["dir"]["attached"], false);
    let err = request::handle(
        &store_a,
        &json!({"protocol": 2, "op": "publish", "change": c1, "commit": v1, "dir": dir_obj}),
    )
    .unwrap_err();
    assert_eq!(err.code, "closed");
    assert!(attached_da().is_empty());
}

#[test]
fn connect_flushes_seq_and_request_clears_warnings_per_call() {
    let repo = Repo::new("connect-and-warnings");
    let _ = repo.commit("base");
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();

    let conn = request::handle(
        &store,
        &json!({
            "protocol": 2,
            "op": "connect",
            "dir": "/wt/one",
            "dir_id": "d1",
            "branch": "aigit/one",
        }),
    )
    .unwrap();
    let seq = conn["seq"].as_i64().unwrap();
    assert!(seq > 0, "{conn}");
    assert!(conn.get("warnings").is_none(), "{conn}");

    let db = Connection::open(store.dir.join("state.db")).unwrap();
    let durable: i64 = db
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key='events_durable'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(durable >= seq, "events_durable {durable} < seq {seq}");
}
