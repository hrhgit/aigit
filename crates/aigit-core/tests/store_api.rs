//! Contract tests for encapsulated `Store` metadata/lock APIs.
mod common;

use aigit_core::git::MAIN;
use aigit_core::platform::{lock_at, try_take};
use aigit_core::request;
use aigit_core::store::Store;
use common::{Repo, durable_events, meta_value, set_meta};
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
    // Another test thread may be starting git right now: between its fork and
    // exec the child briefly holds a copy of `first`, so the lock is free a
    // moment later rather than at once.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !try_take(&second).unwrap() {
        assert!(std::time::Instant::now() < deadline, "lock never freed");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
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
    assert_eq!(
        meta_value(&store, "last_main").as_deref(),
        Some(m1.as_str())
    );

    // Explicit invalidation (e.g. `request --stream` between lines) forces fresh check.
    store.done();
    assert_eq!(main_of(), m1);
}

#[test]
fn attached_changes_and_closed_idempotent_publish() {
    let repo_a = Repo::new("center-a-attached");
    let _ = repo_a.commit("base");
    let store_a = Store::init(&repo_a.dir().join(".git"), &repo_a.dir(), Some("main")).unwrap();

    // Publish one change with `dir` in center A, then verify `op: "changes"` (`attached` / `dir_id`).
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

    let durable = durable_events(&store);
    assert!(durable >= seq, "events_durable {durable} < seq {seq}");
}

#[test]
fn machine_id_is_cached_per_store() {
    let repo = Repo::new("store-machine-cache");
    let _ = repo.commit("base");
    let common = repo.dir().join(".git");
    let store = Store::init(&common, &repo.dir(), Some("main")).unwrap();
    let main = json!({"protocol": 2, "op": "main", "on_disk": true});
    let machine = |store: &Store| request::handle(store, &main).unwrap()["machine"].clone();
    let original = machine(&store);

    let replacement = "0123456789abcdef0123456789abcdef";
    assert_ne!(original, replacement);
    set_meta(&store, "machine", Some(replacement));
    store.done();

    assert_eq!(machine(&store), original);
    assert_eq!(machine(&Store::open(&common).unwrap()), replacement);
}

#[test]
fn store_done_clears_reconcile_rules_and_git_config_cache() {
    let repo = Repo::new("store-done-refresh");
    let _ = repo.commit("base");
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();

    let first = request::handle(&store, &json!({"protocol": 2, "op": "main"})).unwrap();
    let rules_before = first["merge_rules"].as_str().unwrap().to_string();

    // Change merge rules externally via git config & attributes, then call ONLY `store.done()`.
    repo.git(&["config", "merge.custom.driver", "true"]);
    std::fs::write(
        repo.dir().join(".git/info/attributes"),
        "*.txt merge=custom\n",
    )
    .unwrap();
    store.done();

    let second = request::handle(&store, &json!({"protocol": 2, "op": "main"})).unwrap();
    let rules_after = second["merge_rules"].as_str().unwrap().to_string();
    assert_ne!(
        rules_before, rules_after,
        "Store::done() alone must clear git/rules cache so external merge rule changes take effect"
    );
}

#[test]
fn pass_reads_fresh_pre_land_config_even_on_long_lived_store() {
    let repo = Repo::new("pass-fresh-preland");
    let main = repo.commit("base");
    let common = repo.dir().join(".git");
    let long_lived = Store::init(&common, &repo.dir(), Some("main")).unwrap();

    // Warm the long-lived store's `gix` config snapshot BEFORE `aigit.preLand` is added
    // (mirrors `aigit events --wait` warming `Store` before `aigit plugin add --pre-land`).
    request::handle(&long_lived, &json!({"protocol": 2, "op": "events"})).unwrap();

    // Register `aigit.preLand = gate` externally via git CLI, then publish + enqueue via a fresh store.
    repo.git(&["config", "--add", "aigit.preLand", "gate"]);
    let fresh = Store::open(&common).unwrap();
    let cid = "11223344556677889900aabbccddeeff";
    std::fs::write(repo.dir().join("new.txt"), "new content\n").unwrap();
    repo.git(&["add", "new.txt"]);
    let tree = repo.git(&["write-tree"]);
    let v1 = fresh
        .git
        .commit_tree(
            &tree,
            &[&main],
            &format!("v1\n\nAigit-Change: {cid}\n"),
            &fresh.git.ident(),
            1_700_000_099,
        )
        .unwrap();
    request::handle(
        &fresh,
        &json!({"protocol": 2, "op": "publish", "change": cid, "commit": v1}),
    )
    .unwrap();
    let enq = request::handle(
        &fresh,
        &json!({"protocol": 2, "op": "enqueue", "change": cid, "version": v1}),
    )
    .unwrap();
    assert_eq!(enq["state"], "queued", "{enq}");

    // Now the long-lived store runs `op: "queue"` WITHOUT calling `done()`.
    // `pass_locked` MUST read `aigit.preLand` fresh and MUST NOT bypass `gate` to land it.
    let q = request::handle(&long_lived, &json!({"protocol": 2, "op": "queue"})).unwrap();
    assert_eq!(q["entries"][0]["state"], "queued", "{q}");
    assert_eq!(q["entries"][0]["checks"][0]["by"], "gate", "{q}");
    assert_eq!(
        fresh
            .git
            .ref_commit(aigit_core::git::MAIN)
            .unwrap()
            .as_deref(),
        Some(main.as_str()),
        "long-lived store must not land while aigit.preLand=gate has no verdict"
    );
}

#[test]
fn request_check_validates_types_and_nested_keys_before_opening_center() {
    let cases = [
        (
            json!({"protocol": 2, "op": "events", "since": "abc"}),
            "since",
            "整数",
        ),
        (
            json!({"protocol": 2, "op": "advance", "commit": "abc", "merge": "true"}),
            "merge",
            "布尔",
        ),
        (
            json!({"protocol": 2, "op": "publish", "change": "01234567", "commit": "abc", "title": 123}),
            "title",
            "字符串",
        ),
        (
            json!({"protocol": 2, "op": "publish", "change": "01234567", "commit": "abc", "dir": {"unknown": 1}}),
            "unknown",
            "publish.dir",
        ),
        (
            json!({"protocol": 2, "op": "changes", "open": true, "events": {"since": "bad"}}),
            "since",
            "整数",
        ),
        (
            json!({"protocol": 2, "op": "changes", "open": true, "events": {"unknown": 1}}),
            "unknown",
            "changes.events",
        ),
        (
            json!({"protocol": 2, "op": "cancel", "entry": 1, "expect": {"unknown": 1}}),
            "unknown",
            "expect",
        ),
    ];
    for (req, k1, k2) in cases {
        let e = request::check(&req).unwrap_err();
        assert_eq!(e.code, "usage", "req={req} err={e:?}");
        assert!(
            e.message.contains(k1) && e.message.contains(k2),
            "req={req} message={}",
            e.message
        );
    }
}
