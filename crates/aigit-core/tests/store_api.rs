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

#[test]
fn reconcile_cache_short_circuits_until_main_moves_or_cleared() {
    let repo = Repo::new("reconcile-cache");
    let _ = repo.commit("base");
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    let m0 = store.reconcile().unwrap();
    assert_eq!(store.reconcile().unwrap(), m0);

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
    assert_eq!(store.reconcile().unwrap(), m1);
    assert_eq!(
        store.meta("last_main").unwrap().as_deref(),
        Some(m1.as_str())
    );

    // Explicit invalidation (e.g. `request --stream` between lines) forces fresh check.
    store.clear_reconcile_cache();
    assert_eq!(store.reconcile().unwrap(), m1);
}

#[test]
fn attached_origins_and_closed_idempotent_publish() {
    let repo_a = Repo::new("center-a-attached");
    let _ = repo_a.commit("base");
    let store_a = Store::init(&repo_a.dir().join(".git"), &repo_a.dir(), Some("main")).unwrap();

    // Publish one change with `dir` in center A, then verify `attached_on`, `attached_to`, `change_state`.
    let base_a = store_a.reconcile().unwrap();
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
    let machine_a = store_a.machine_id().unwrap();
    let dir_obj =
        json!({"machine": machine_a, "path": "/wt/a", "git_dir": "worktrees/a", "id": "da"});
    request::handle(
        &store_a,
        &json!({"op": "publish", "change": c1, "commit": v1, "dir": dir_obj}),
    )
    .unwrap();
    assert_eq!(store_a.change_state(c1).unwrap().as_deref(), Some("open"));
    assert_eq!(store_a.attached_to(&machine_a, "da").unwrap(), vec![c1]);
    assert_eq!(store_a.attached_on(&machine_a).unwrap().len(), 1);

    // Closing detaches; idempotent republish on closed rejects with `closed` and never re-attaches.
    request::handle(
        &store_a,
        &json!({"op": "close", "change": c1, "reason": "done"}),
    )
    .unwrap();
    assert_eq!(store_a.change_state(c1).unwrap().as_deref(), Some("closed"));
    assert!(store_a.attached_to(&machine_a, "da").unwrap().is_empty());
    let err = request::handle(
        &store_a,
        &json!({"op": "publish", "change": c1, "commit": v1, "dir": dir_obj}),
    )
    .unwrap_err();
    assert_eq!(err.code, "closed");
    assert!(store_a.attached_to(&machine_a, "da").unwrap().is_empty());
}

#[test]
fn per_center_dir_meta_migration_runs_for_each_center() {
    let repo_a = Repo::new("center-a-dirmeta");
    let _ = repo_a.commit("base");
    let repo_b = Repo::new("center-b-dirmeta");
    let _ = repo_b.commit("base");
    let store_a = Store::init(&repo_a.dir().join(".git"), &repo_a.dir(), Some("main")).unwrap();
    let store_b = Store::init(&repo_b.dir().join(".git"), &repo_b.dir(), Some("main")).unwrap();

    // W20 #2: per-center `dir_meta_migrated` migrates BOTH centers sequentially on one thread.
    let c1 = "aaaa1111bbbb2222cccc3333dddd4444";
    let c2 = "bbbb1111cccc2222dddd3333eeee4444";
    for (st, cid, ts) in [(&store_a, c1, 1_700_000_030), (&store_b, c2, 1_700_000_040)] {
        let base = st.reconcile().unwrap();
        let tree = st.git.tree_of(&base).unwrap();
        let ver = st
            .git
            .commit_tree(
                &tree,
                &[&base],
                &format!("t\n\nAigit-Change: {cid}\n"),
                &st.git.ident(),
                ts,
            )
            .unwrap();
        request::handle(st, &json!({"op": "publish", "change": cid, "commit": ver})).unwrap();
        assert!(st.dir_meta_migrated().unwrap());
        st.delete_metas(&[aigit_core::store::DIR_META_MIGRATED])
            .unwrap();
    }
    store_a
        .set_meta(&format!("dir:{c1}"), r#"{"dir":"worktrees/a","id":"da"}"#)
        .unwrap();
    store_b
        .set_meta(&format!("dir:{c2}"), r#"{"dir":"worktrees/b","id":"db"}"#)
        .unwrap();
    let machine_a = store_a.machine_id().unwrap();
    let machine_b = store_b.machine_id().unwrap();
    for (st, cid, mach, gd, id) in [
        (&store_a, c1, &machine_a, "worktrees/a", "da"),
        (&store_b, c2, &machine_b, "worktrees/b", "db"),
    ] {
        assert!(!st.dir_meta_migrated().unwrap());
        let rows = st.legacy_dir_metas().unwrap();
        assert_eq!(rows.len(), 1);
        st.apply_legacy_dir_origins(&[aigit_core::store::LegacyOrigin {
            key: rows[0].0.clone(),
            change: cid.to_string(),
            machine: mach.clone(),
            path: Some(format!("/wt/{id}")),
            git_dir: gd.to_string(),
            id: Some(id.to_string()),
        }])
        .unwrap();
        assert!(st.dir_meta_migrated().unwrap());
        assert!(st.legacy_dir_metas().unwrap().is_empty());
    }
    assert_eq!(store_a.attached_to(&machine_a, "da").unwrap(), vec![c1]);
    assert_eq!(store_b.attached_to(&machine_b, "db").unwrap(), vec![c2]);
}

// W11.2: 落地还只在 claims 里时就被撤回（advance(L1) -> advance(R1) -> publish(V1)），
// settle 不能再把 L1 写成落地，也不能发 landed 事件。
#[test]
fn reverted_claim_is_not_settled_as_landing_when_version_arrives() {
    let repo = Repo::new("w11-claim-revert");
    let _ = repo.commit("base");
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    let m0 = store.reconcile().unwrap();
    let base_tree = store.git.tree_of(&m0).unwrap();

    let change = "cc11dd22ee33ff440011223344556677";
    let v1 = store
        .git
        .commit_tree(
            &base_tree,
            &[&m0],
            &format!("v1\n\nAigit-Change: {change}\n"),
            &store.git.ident(),
            1_700_000_100,
        )
        .unwrap();
    let l1 = store
        .git
        .commit_tree(
            &base_tree,
            &[&m0],
            &format!("land v1\n\nAigit-Change: {change}\nAigit-Version: {v1}\n"),
            &store.git.ident(),
            1_700_000_101,
        )
        .unwrap();
    let r1 = store
        .git
        .commit_tree(
            &base_tree,
            &[&l1],
            &format!("revert l1\n\nAigit-Revert: {l1}\n"),
            &store.git.ident(),
            1_700_000_102,
        )
        .unwrap();

    request::handle(
        &store,
        &json!({"op": "advance", "commit": l1, "landings": true}),
    )
    .unwrap();
    request::handle(
        &store,
        &json!({"op": "advance", "commit": r1, "landings": true}),
    )
    .unwrap();
    request::handle(
        &store,
        &json!({"op": "publish", "change": change, "commit": v1}),
    )
    .unwrap();

    let shown = request::handle(&store, &json!({"op": "show", "id": change})).unwrap();
    assert_eq!(
        shown["landed"],
        json!([]),
        "reverted claim must not be recorded in landings: {shown}"
    );
    let evs = request::handle(&store, &json!({"op": "events", "change": change})).unwrap();
    let landed_evs: Vec<_> = evs["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "landed")
        .collect();
    assert!(
        landed_evs.is_empty(),
        "reverted claim must not emit landed event: {evs}"
    );
}
