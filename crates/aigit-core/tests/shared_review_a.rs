//! Regression tests for review findings K-01 through K-05 (landing/revert state
//! machine, state-diff events, trunk order on late publish, change reopening,
//! and parent-order invariance).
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

fn tree_with(repo: &Repo, base: &str, files: &[(&str, &str)]) -> String {
    let dir = repo.dir();
    repo.git(&["checkout", "-q", "--detach", base]);
    for (path, content) in files {
        let p = dir.join(path);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
    }
    repo.git(&["add", "-A"]);
    let tree = repo.git(&["write-tree"]);
    repo.git(&["reset", "--hard", "-q", base]);
    tree
}

fn init_one(name: &str) -> (Repo, Store, String) {
    let repo = Repo::new(name);
    fs::write(repo.dir().join("f.txt"), "line1\nline2\nline3\nline4\n").unwrap();
    repo.git(&["add", "f.txt"]);
    repo.git(&["commit", "-q", "-m", "init"]);
    let base = repo.git(&["rev-parse", "HEAD"]);
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    (repo, store, base)
}

#[allow(clippy::too_many_arguments)]
fn make_ver(
    store: &Store,
    repo: &Repo,
    change: &str,
    base: &str,
    file: &str,
    content: &str,
    title: &str,
    publish: bool,
) -> String {
    let tree = tree_with(repo, base, &[(file, content)]);
    let msg = format!("{title}\n\nAigit-Change: {change}\n");
    let commit = store
        .git
        .commit_tree(&tree, &[base], &msg, &store.git.ident(), 1_700_000_000)
        .unwrap();
    repo.git(&[
        "update-ref",
        &format!("refs/aigit/v/{change}/{commit}"),
        &commit,
    ]);
    if publish {
        let r = req(
            store,
            json!({"op": "publish", "change": change, "commit": commit}),
        );
        assert_eq!(r["added"], json!(true), "{r}");
    }
    commit
}

fn raw_commit(store: &Store, tree: &str, parents: &[&str], msg: &str, ts: i64) -> String {
    store
        .git
        .commit_tree(tree, parents, msg, &store.git.ident(), ts)
        .unwrap()
}

fn events_of(store: &Store, kind: &str, change: &str) -> Vec<Value> {
    req(store, json!({"op": "events", "since": 0}))["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == kind && e["change"] == change)
        .cloned()
        .collect()
}

fn k01_run(name: &str, publish_before: bool) {
    let (repo, store, base) = init_one(name);
    let ch = "11111111111111111111111111111111";
    let v1 = make_ver(
        &store,
        &repo,
        ch,
        &base,
        "a.txt",
        "v1\n",
        "v1",
        publish_before,
    );
    let t_v1 = store.git.tree_of(&v1).unwrap();
    let t_base = store.git.tree_of(&base).unwrap();
    let land_msg = format!("land v1\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n");

    let l_old = raw_commit(&store, &t_v1, &[&base], &land_msg, 1_700_000_010);
    req(
        &store,
        json!({"op": "advance", "commit": l_old, "shared": true}),
    );

    let l_new = raw_commit(&store, &t_v1, &[&l_old], &land_msg, 1_700_000_020);
    let rev_msg = format!("revert old\n\nAigit-Revert: {l_old}\n");
    let r_old = raw_commit(&store, &t_base, &[&l_old], &rev_msg, 1_700_000_021);
    // S = merge(p1=l_new, p2=r_old) puts l_new BEFORE r_old in topo order.
    let s = raw_commit(&store, &t_v1, &[&l_new, &r_old], "sub-merge", 1_700_000_030);
    let m = raw_commit(&store, &t_v1, &[&l_old, &s], "merge", 1_700_000_040);
    req(
        &store,
        json!({"op": "advance", "commit": m, "shared": true}),
    );
    if !publish_before {
        req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    }

    let view = req(
        &store,
        json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
    );
    let c = &view["changes"][0];
    assert_eq!(c["landing_count"], 1, "{c}");
    assert_eq!(c["latest_landed"], true, "{c}");
    assert_eq!(c["last_landing"]["main_commit"], l_new, "{c}");
    let landings = c["landings"].as_array().unwrap();
    assert_eq!(landings.len(), 2, "{c}");
    assert_eq!(landings[0]["main_commit"], l_old, "{c}");
    assert_eq!(landings[0]["reverted"], r_old, "{c}");
    assert_eq!(landings[1]["main_commit"], l_new, "{c}");
    assert!(landings[1]["reverted"].is_null(), "{c}");

    // Reverting already-reverted l_old must be rejected; rollback to base must clear l_new.
    assert_eq!(
        req_err(&store, json!({"op": "enqueue", "revert": l_old})).code,
        "reverted"
    );
    let rb = req(
        &store,
        json!({"op": "enqueue", "to": base, "expect": {"main": m}}),
    );
    assert_eq!(rb["state"], "landed", "{rb}");
    let after = req(&store, json!({"op": "changes", "ids": [ch]}));
    assert_eq!(after["changes"][0]["landing_count"], 0, "{after}");
    assert_eq!(after["changes"][0]["latest_landed"], false, "{after}");
}

#[test]
fn k01_same_batch_reland_before_prior_revert_in_topo_order() {
    k01_run("k01-known", true);
    k01_run("k01-pending", false);
}

#[test]
fn k02_m2a_staying_live_across_side_branch_merge_emits_no_reverted() {
    let (repo, store, base) = init_one("k02-m2a");
    let ch = "21111111111111111111111111111111";
    let v1 = make_ver(&store, &repo, ch, &base, "a.txt", "v1\n", "v1", true);
    assert_eq!(
        req(
            &store,
            json!({"op": "enqueue", "change": ch, "version": v1})
        )["state"],
        "landed"
    );
    let l_a = store.git.ref_commit(MAIN).unwrap().unwrap();
    req(
        &store,
        json!({"op": "close", "change": ch, "reason": "landed"}),
    );

    let t_v1 = store.git.tree_of(&v1).unwrap();
    let t_base = store.git.tree_of(&base).unwrap();
    let l_b = raw_commit(
        &store,
        &t_v1,
        &[&base],
        &format!("b land\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
        1_700_000_050,
    );
    let r_b = raw_commit(
        &store,
        &t_base,
        &[&l_b],
        &format!("b rev\n\nAigit-Revert: {l_b}\n"),
        1_700_000_060,
    );
    let m = raw_commit(
        &store,
        &t_v1,
        &[&r_b, &l_a],
        "merge rb and la",
        1_700_000_070,
    );
    req(
        &store,
        json!({"op": "advance", "commit": m, "shared": true}),
    );

    let c = &req(&store, json!({"op": "changes", "ids": [ch]}))["changes"][0];
    assert_eq!(c["landing_count"], 1, "{c}");
    assert_eq!(c["state"], "closed", "{c}");
    assert_eq!(events_of(&store, "reverted", ch).len(), 0);
    assert_eq!(events_of(&store, "landed", ch).len(), 1);
}

#[test]
fn k02_m2b_live_to_reverted_via_side_branch_merge_emits_reverted_and_reopens() {
    let (repo, store, base) = init_one("k02-m2b");
    let ch = "22222222222222222222222222222222";
    let v1 = make_ver(&store, &repo, ch, &base, "a.txt", "v1\n", "v1", true);
    assert_eq!(
        req(
            &store,
            json!({"op": "enqueue", "change": ch, "version": v1})
        )["state"],
        "landed"
    );
    let l1 = store.git.ref_commit(MAIN).unwrap().unwrap();
    assert_eq!(
        req(&store, json!({"op": "enqueue", "revert": l1}))["state"],
        "landed"
    );
    assert_eq!(
        req(
            &store,
            json!({"op": "enqueue", "change": ch, "version": v1})
        )["state"],
        "landed"
    );
    let l_a2 = store.git.ref_commit(MAIN).unwrap().unwrap();
    req(
        &store,
        json!({"op": "close", "change": ch, "reason": "landed"}),
    );

    let t_base = store.git.tree_of(&base).unwrap();
    let r_a2 = raw_commit(
        &store,
        &t_base,
        &[&l_a2],
        &format!("rev2\n\nAigit-Revert: {l_a2}\n"),
        1_700_000_080,
    );
    let c_b = raw_commit(&store, &t_base, &[&base], "plain b", 1_700_000_081);
    let m = raw_commit(
        &store,
        &t_base,
        &[&c_b, &r_a2],
        "merge cb and ra2",
        1_700_000_082,
    );
    req(
        &store,
        json!({"op": "advance", "commit": m, "shared": true}),
    );

    let c = &req(&store, json!({"op": "changes", "ids": [ch]}))["changes"][0];
    assert_eq!(c["landing_count"], 0, "{c}");
    assert_eq!(c["state"], "open", "{c}");
    let revs = events_of(&store, "reverted", ch);
    assert_eq!(revs.len(), 2, "{revs:?}");
    assert_eq!(revs[1]["data"]["landing"], l_a2, "{revs:?}");
    assert_eq!(revs[1]["data"]["main"], r_a2, "{revs:?}");
    assert_eq!(revs[1]["data"]["reopened"], true, "{revs:?}");
}

#[test]
fn k02_m2c_multi_target_revert_replay_does_not_emit_dangling_landed() {
    let (repo, store, base) = init_one("k02-m2c");
    let ch1 = "23111111111111111111111111111111";
    let ch2 = "23222222222222222222222222222222";
    let v1 = make_ver(&store, &repo, ch1, &base, "a.txt", "v1\n", "v1", true);
    let v2 = make_ver(&store, &repo, ch2, &base, "b.txt", "v2\n", "v2", true);
    assert_eq!(
        req(
            &store,
            json!({"op": "enqueue", "change": ch1, "version": v1})
        )["state"],
        "landed"
    );
    let l1 = store.git.ref_commit(MAIN).unwrap().unwrap();
    req(
        &store,
        json!({"op": "close", "change": ch1, "reason": "landed"}),
    );
    req(
        &store,
        json!({"op": "close", "change": ch2, "reason": "landed"}),
    );

    let t_v2 = store.git.tree_of(&v2).unwrap();
    let t_base = store.git.tree_of(&base).unwrap();
    let l2 = raw_commit(
        &store,
        &t_v2,
        &[&base],
        &format!("l2\n\nAigit-Change: {ch2}\nAigit-Version: {v2}\n"),
        1_700_000_090,
    );
    let r_both = raw_commit(
        &store,
        &t_base,
        &[&l1],
        &format!("rboth\n\nAigit-Revert: {l1}\nAigit-Revert: {l2}\n"),
        1_700_000_091,
    );
    req(
        &store,
        json!({"op": "advance", "commit": r_both, "shared": true}),
    );
    let m = raw_commit(
        &store,
        &t_base,
        &[&l2, &r_both],
        "merge l2 and rboth",
        1_700_000_092,
    );
    req(
        &store,
        json!({"op": "advance", "commit": m, "shared": true}),
    );

    let c2 = &req(&store, json!({"op": "changes", "ids": [ch2]}))["changes"][0];
    assert_eq!(c2["landing_count"], 0, "{c2}");
    // Before M ch2 was not live; after M ch2 is still not live -> neither landed nor reverted.
    assert_eq!(events_of(&store, "landed", ch2).len(), 0);
    assert_eq!(events_of(&store, "reverted", ch2).len(), 0);
}

#[test]
fn k02_m2d_rewrite_reconcile_emits_state_diff_events_and_reopens() {
    let (repo, store, base) = init_one("k02-m2d");
    let ch = "24111111111111111111111111111111";
    let v1 = make_ver(&store, &repo, ch, &base, "a.txt", "v1\n", "v1", true);
    assert_eq!(
        req(
            &store,
            json!({"op": "enqueue", "change": ch, "version": v1})
        )["state"],
        "landed"
    );
    let l1 = store.git.ref_commit(MAIN).unwrap().unwrap();
    assert_eq!(
        req(&store, json!({"op": "enqueue", "revert": l1}))["state"],
        "landed"
    );
    let r1 = store.git.ref_commit(MAIN).unwrap().unwrap();
    assert_eq!(
        req(
            &store,
            json!({"op": "enqueue", "change": ch, "version": v1})
        )["state"],
        "landed"
    );
    let l2 = store.git.ref_commit(MAIN).unwrap().unwrap();
    req(
        &store,
        json!({"op": "close", "change": ch, "reason": "landed"}),
    );

    // Rewrite main back from L2 to R1: live -> reverted must emit reverted and reopen.
    repo.git(&["update-ref", MAIN, &r1]);
    req(&store, json!({"op": "main"}));
    let c = &req(&store, json!({"op": "changes", "ids": [ch]}))["changes"][0];
    assert_eq!(c["state"], "open", "{c}");
    assert_eq!(c["landing_count"], 0, "{c}");
    let revs = events_of(&store, "reverted", ch);
    assert_eq!(revs.len(), 2, "{revs:?}");
    assert_eq!(revs[1]["data"]["landing"], l2, "{revs:?}");
    assert_eq!(revs[1]["data"]["reopened"], true, "{revs:?}");

    // Rewrite main back from R1 to L1: reverted -> live must emit landed.
    repo.git(&["update-ref", MAIN, &l1]);
    req(&store, json!({"op": "main"}));
    let lands = events_of(&store, "landed", ch);
    assert_eq!(lands.len(), 3, "{lands:?}");
    assert_eq!(lands[2]["data"]["main"], l1, "{lands:?}");
}

#[test]
fn k03_out_of_order_publish_preserves_trunk_order() {
    let (repo, store, base) = init_one("k03-order");
    let ch = "31111111111111111111111111111111";
    let v1 = make_ver(&store, &repo, ch, &base, "a.txt", "1\n", "v1", false);
    let v2 = make_ver(&store, &repo, ch, &base, "b.txt", "2\n", "v2", false);
    let t1 = store.git.tree_of(&v1).unwrap();
    let t2 = tree_with(&repo, &base, &[("a.txt", "1\n"), ("b.txt", "2\n")]);
    let l1 = raw_commit(
        &store,
        &t1,
        &[&base],
        &format!("l1\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
        1_700_000_010,
    );
    let l2 = raw_commit(
        &store,
        &t2,
        &[&l1],
        &format!("l2\n\nAigit-Change: {ch}\nAigit-Version: {v2}\n"),
        1_700_000_020,
    );

    req(
        &store,
        json!({"op": "advance", "commit": l2, "shared": true}),
    );
    // Publish v2 FIRST, then v1 SECOND (opposite of trunk order).
    req(&store, json!({"op": "publish", "change": ch, "commit": v2}));
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));

    let c = &req(
        &store,
        json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
    )["changes"][0];
    assert_eq!(c["last_landing"]["main_commit"], l2, "{c}");
    assert_eq!(c["last_landing"]["version"], v2, "{c}");
    let mcs: Vec<&str> = c["landings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["main_commit"].as_str().unwrap())
        .collect();
    assert_eq!(mcs, vec![l1.as_str(), l2.as_str()], "{c}");
}

#[test]
fn k04_reopen_on_any_live_landing_loss_per_item3() {
    let (repo, store, base) = init_one("k04-reopen");
    let ch = "41111111111111111111111111111111";
    let v1 = make_ver(&store, &repo, ch, &base, "a.txt", "1\n", "v1", true);
    assert_eq!(
        req(
            &store,
            json!({"op": "enqueue", "change": ch, "version": v1})
        )["state"],
        "landed"
    );
    let l1 = store.git.ref_commit(MAIN).unwrap().unwrap();
    let v2 = make_ver(&store, &repo, ch, &l1, "b.txt", "2\n", "v2", true);
    assert_eq!(
        req(
            &store,
            json!({"op": "enqueue", "change": ch, "version": v2})
        )["state"],
        "landed"
    );
    let l2 = store.git.ref_commit(MAIN).unwrap().unwrap();
    req(
        &store,
        json!({"op": "close", "change": ch, "reason": "landed"}),
    );

    // Subcase 1 (Item 3 / R-11): reverting l1 while l2 stays live REOPENS `closed(landed)`.
    assert_eq!(
        req(&store, json!({"op": "enqueue", "revert": l1}))["state"],
        "landed"
    );
    let c = &req(&store, json!({"op": "changes", "ids": [ch]}))["changes"][0];
    assert_eq!(
        (&c["state"], &c["landing_count"]),
        (&json!("open"), &json!(1))
    );
    assert_eq!(
        events_of(&store, "reverted", ch).last().unwrap()["data"]["reopened"],
        true
    );

    // Subcase 2 (Item 2 & 3 / R-04): re-close, then same-batch revert of l2 + new landing l1b
    // emits reverted(l2, reopened=true) + landed(l1b) and reopens the change.
    req(
        &store,
        json!({"op": "close", "change": ch, "reason": "landed"}),
    );
    let m_cur = store.git.ref_commit(MAIN).unwrap().unwrap();
    let (t_base, t_v1) = (
        store.git.tree_of(&base).unwrap(),
        store.git.tree_of(&v1).unwrap(),
    );
    let r2 = raw_commit(
        &store,
        &t_base,
        &[&m_cur],
        &format!("r2\n\nAigit-Revert: {l2}\n"),
        1_700_000_050,
    );
    let l1b = raw_commit(
        &store,
        &t_v1,
        &[&r2],
        &format!("l1b\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
        1_700_000_051,
    );
    let m2 = raw_commit(
        &store,
        &t_v1,
        &[&m_cur, &l1b],
        "merge r2+l1b",
        1_700_000_052,
    );
    req(
        &store,
        json!({"op": "advance", "commit": m2, "shared": true}),
    );
    let c = &req(&store, json!({"op": "changes", "ids": [ch]}))["changes"][0];
    assert_eq!(
        (&c["state"], &c["landing_count"]),
        (&json!("open"), &json!(1))
    );
    assert_eq!(
        events_of(&store, "reverted", ch).last().unwrap()["data"]["reopened"],
        true
    );

    assert_linear_revert_reland_emits_and_reopens(&store, ch, &v1, &t_base, &t_v1, &m2, &l1b);
}

fn assert_linear_revert_reland_emits_and_reopens(
    store: &Store,
    ch: &str,
    v1: &str,
    t_base: &str,
    t_v1: &str,
    m2: &str,
    l1b: &str,
) {
    req(
        store,
        json!({"op": "close", "change": ch, "reason": "landed"}),
    );
    let rev_before = events_of(store, "reverted", ch).len();
    let r1b = raw_commit(
        store,
        t_base,
        &[m2],
        &format!("r1b\n\nAigit-Revert: {l1b}\n"),
        1_700_000_060,
    );
    let l1c = raw_commit(
        store,
        t_v1,
        &[&r1b],
        &format!("l1c\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
        1_700_000_061,
    );
    req(
        store,
        json!({"op": "advance", "commit": l1c, "shared": true}),
    );
    assert_eq!(
        req(store, json!({"op": "changes", "ids": [ch]}))["changes"][0]["state"],
        "open"
    );
    let revs = events_of(store, "reverted", ch);
    assert_eq!(revs.len(), rev_before + 1);
    assert_eq!(revs.last().unwrap()["data"]["landing"], l1b);
    assert_eq!(revs.last().unwrap()["data"]["reopened"], true);
}

#[test]
fn k04_non_landed_close_reason_stays_closed_per_queue_v3() {
    let (repo, store, base) = init_one("k04-reopen-reason");
    let ch2 = "42222222222222222222222222222222";
    let w1 = make_ver(&store, &repo, ch2, &base, "c.txt", "c\n", "w1", true);
    assert_eq!(
        req(
            &store,
            json!({"op": "enqueue", "change": ch2, "version": w1})
        )["state"],
        "landed"
    );
    let lw = store.git.ref_commit(MAIN).unwrap().unwrap();
    req(
        &store,
        json!({"op": "close", "change": ch2, "reason": "done"}),
    );
    assert_eq!(
        req(&store, json!({"op": "enqueue", "revert": lw}))["state"],
        "landed"
    );
    let c2 = &req(&store, json!({"op": "changes", "ids": [ch2]}))["changes"][0];
    assert_eq!(c2["state"], "closed", "{c2}");
    assert_eq!(
        events_of(&store, "reverted", ch2)[0]["data"]["reopened"],
        false
    );
}
