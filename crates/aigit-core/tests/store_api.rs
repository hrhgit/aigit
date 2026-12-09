//! Contract tests for encapsulated `Store` metadata/lock APIs and
//! `dropped::lost_between` (unreconciled landings, reverted landings, root commits).
mod common;

use aigit_core::dropped;
use aigit_core::request;
use aigit_core::store::{MAIN, Store, lock_at, try_take};
use common::Repo;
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
        &json!({"op": "publish", "change": change, "commit": commit}),
    )
    .unwrap();
    assert_eq!(res["added"], json!(true), "publish failed: {res}");
    commit
}

#[test]
fn lost_between_reconciles_unseen_landings_and_handles_reverts_and_roots() {
    let repo = Repo::new("lost-between");
    let base = repo.commit("base");
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();

    let c1 = "1111111111111111";
    let c2 = "2222222222222222";
    let c3 = "3333333333333333";

    let tree1 = {
        fs::write(repo.dir().join("a.txt"), "from-a\n").unwrap();
        repo.git(&["add", "a.txt"]);
        repo.git(&["write-tree"])
    };
    let v1 = publish_version(&store, c1, &tree1, &base, "add a");

    let tree2 = {
        fs::write(repo.dir().join("b.txt"), "from-b\n").unwrap();
        repo.git(&["add", "b.txt"]);
        repo.git(&["write-tree"])
    };
    let v2 = publish_version(&store, c2, &tree2, &base, "add b");
    let v3 = publish_version(&store, c3, &tree1, &base, "root a");

    // Advance `refs/aigit/main` directly with two landings without calling
    // `reconcile` beforehand so `lost_between` must reconcile first.
    let msg1 = format!("land a\n\nAigit-Change: {c1}\nAigit-Version: {v1}\n");
    let land1 = store
        .git
        .commit_tree(&tree1, &[&base], &msg1, &store.git.ident(), 1_700_000_001)
        .unwrap();
    let msg2 = format!("land b\n\nAigit-Change: {c2}\nAigit-Version: {v2}\n");
    let land2 = store
        .git
        .commit_tree(&tree2, &[&land1], &msg2, &store.git.ident(), 1_700_000_002)
        .unwrap();
    assert!(
        store
            .git
            .update_ref(MAIN, &land2, Some(&base), None)
            .unwrap()
            .is_at_target()
    );

    let (lost, files) = dropped::lost_between(&store, &base, &land2).unwrap();
    assert_eq!(lost, vec![land1.clone(), land2.clone()]);
    assert_eq!(files, vec!["a.txt", "b.txt"]);

    // Add a revert commit taking back `land1`: only `land2` remains active.
    let revert_msg = format!("revert a\n\nAigit-Revert: {land1}\n");
    let reverted = store
        .git
        .commit_tree(
            &tree2,
            &[&land2],
            &revert_msg,
            &store.git.ident(),
            1_700_000_003,
        )
        .unwrap();
    assert!(
        store
            .git
            .update_ref(MAIN, &reverted, Some(&land2), None)
            .unwrap()
            .is_at_target()
    );
    let (lost_after, files_after) = dropped::lost_between(&store, &base, &reverted).unwrap();
    assert_eq!(lost_after, vec![land2]);
    assert_eq!(files_after, vec!["b.txt"]);

    // Root-commit landing (no parents) must still report its files via empty_tree.
    let root_msg = format!("root land\n\nAigit-Change: {c3}\nAigit-Version: {v3}\n");
    let root_land = store
        .git
        .commit_tree(&tree1, &[], &root_msg, &store.git.ident(), 1_700_000_004)
        .unwrap();
    assert!(
        store
            .git
            .update_ref(MAIN, &root_land, Some(&reverted), None)
            .unwrap()
            .is_at_target()
    );
    let (root_lost, root_files) = dropped::lost_between(&store, &base, &root_land).unwrap();
    assert_eq!(root_lost, vec![root_land]);
    assert!(root_files.contains(&"a.txt".to_string()));
}

#[test]
fn store_meta_helpers_and_try_take_lock_contract() {
    let repo = Repo::new("store-meta-helpers");
    let _ = repo.commit("base");
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();

    // `cas_meta`, `set_metas`, `delete_metas`.
    assert!(!store.cas_meta("k", Some("wrong"), "v1").unwrap());
    assert!(store.cas_meta("k", None, "v1").unwrap());
    assert!(store.cas_meta("k", Some("v1"), "v2").unwrap());
    assert_eq!(store.meta("k").unwrap().as_deref(), Some("v2"));

    store.set_metas(&[("k1", "a"), ("k2", "b")]).unwrap();
    assert_eq!(store.meta("k1").unwrap().as_deref(), Some("a"));
    assert_eq!(store.meta("k2").unwrap().as_deref(), Some("b"));
    store.delete_metas(&["k1", "k"]).unwrap();
    assert_eq!(store.meta("k1").unwrap(), None);
    assert_eq!(store.meta("k").unwrap(), None);
    assert_eq!(store.meta("k2").unwrap().as_deref(), Some("b"));

    // `record_branch_apart` + `init_meta_to_last_event`.
    store
        .record_branch_apart("note_k", "note_v", Some(json!({"branch": "main"})))
        .unwrap();
    assert_eq!(store.meta("note_k").unwrap().as_deref(), Some("note_v"));
    assert!(store.init_meta_to_last_event("cursor").unwrap());
    let cursor: i64 = store.meta("cursor").unwrap().unwrap().parse().unwrap();
    assert!(cursor >= 1);
    assert!(!store.init_meta_to_last_event("cursor").unwrap());

    // `bump_spread_owed` and `clear_spread_owed`.
    store.bump_spread_owed("s_gen", "s_owed").unwrap();
    assert_eq!(store.meta("s_owed").unwrap().as_deref(), Some("1"));
    store.set_meta("seen", "aaa").unwrap();
    // Wrong token -> stays set.
    store
        .clear_spread_owed("s_owed", "99", Some(("seen", "aaa")))
        .unwrap();
    assert_eq!(store.meta("s_owed").unwrap().as_deref(), Some("1"));
    // Mismatched seen -> stays set.
    store
        .clear_spread_owed("s_owed", "1", Some(("seen", "bbb")))
        .unwrap();
    assert_eq!(store.meta("s_owed").unwrap().as_deref(), Some("1"));
    // Exact match -> clears to empty string.
    store
        .clear_spread_owed("s_owed", "1", Some(("seen", "aaa")))
        .unwrap();
    assert_eq!(store.meta("s_owed").unwrap().as_deref(), Some(""));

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
    repo.git(&["config", "aigit.landHere", "false"]);
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();

    let change = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let tree1 = {
        fs::write(repo.dir().join("a.txt"), "from-a\n").unwrap();
        repo.git(&["add", "a.txt"]);
        repo.git(&["write-tree"])
    };
    let v1 = publish_version(&store, change, &tree1, &base, "add a");
    let enq = request::handle(
        &store,
        &json!({"op": "enqueue", "change": change, "version": v1}),
    )
    .unwrap();
    let entry_id = enq["entry"].as_i64().unwrap();

    // `aigit.landHere = false` builds `candidate`, records it on the queue row,
    // and leaves the entry in `waiting` without advancing `refs/aigit/main`.
    aigit_core::queue::run(&store, &|_| {}).unwrap();
    let waiting = request::handle(&store, &json!({"op": "entry", "entry": entry_id})).unwrap();
    assert_eq!(waiting["state"], "waiting", "{waiting}");
    let cand = waiting["candidate"]
        .as_str()
        .expect("waiting entry should record candidate")
        .to_string();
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
    assert_eq!(store.reconcile().unwrap(), r1);

    let after = request::handle(&store, &json!({"op": "entry", "entry": entry_id})).unwrap();
    assert_eq!(
        after["state"], "waiting",
        "same-batch reverted landing must not mark its candidate entry landed: {after}"
    );
    let shown = request::handle(&store, &json!({"op": "show", "id": change})).unwrap();
    assert_eq!(shown["landed"][0]["main"], cand.as_str(), "{shown}");
    assert_eq!(shown["landed"][0]["reverted"], r1.as_str(), "{shown}");
}
