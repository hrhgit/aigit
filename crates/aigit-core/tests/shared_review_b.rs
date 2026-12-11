//! Regression tests for review findings K-06..K-10 and K-12.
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
    fs::write(
        repo.dir().join("f.txt"),
        "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\n",
    )
    .unwrap();
    repo.git(&["add", "f.txt"]);
    repo.git(&["commit", "-q", "-m", "init"]);
    let base = repo.git(&["rev-parse", "HEAD"]);
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    (repo, store, base)
}

fn make_ver(
    store: &Store,
    repo: &Repo,
    change: &str,
    base: &str,
    files: &[(&str, &str)],
    title: &str,
    publish: bool,
) -> String {
    let tree = tree_with(repo, base, files);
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

#[test]
fn k06_rollback_reverts_unpublished_pending_landings() {
    let (repo, store, base) = init_one("k06-rb-pending");
    let ch = "61111111111111111111111111111111";
    let v1 = make_ver(
        &store,
        &repo,
        ch,
        &base,
        &[("p.txt", "pending\n")],
        "v1",
        false,
    );
    let t1 = store.git.tree_of(&v1).unwrap();
    let l1 = raw_commit(
        &store,
        &t1,
        &[&base],
        &format!("l1\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
        1_700_000_010,
    );
    req(
        &store,
        json!({"op": "advance", "commit": l1, "shared": true}),
    );

    let rb = req(
        &store,
        json!({"op": "enqueue", "to": base, "expect": {"main": l1}}),
    );
    assert_eq!(rb["state"], "landed", "{rb}");
    let rb_main = store.git.ref_commit(MAIN).unwrap().unwrap();
    let rb_msg = repo.git(&["log", "-1", "--format=%B", &rb_main]);
    assert!(rb_msg.contains(&format!("Aigit-Revert: {l1}")), "{rb_msg}");

    // Publishing v1 afterwards must recognize it as already reverted, not live.
    let p = req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    assert_eq!(p["landing_count"], 0, "{p}");
    assert_eq!(p["latest_landed"], false, "{p}");
}

#[test]
fn k07_duplicate_revert_of_already_reverted_does_not_break_settle() {
    let (repo, store, base) = init_one("k07-dup-rev");
    let ch = "71111111111111111111111111111111";
    let v1 = make_ver(&store, &repo, ch, &base, &[("a.txt", "v1\n")], "v1", true);
    assert_eq!(
        req(
            &store,
            json!({"op": "enqueue", "change": ch, "version": v1})
        )["state"],
        "landed"
    );
    let l0 = store.git.ref_commit(MAIN).unwrap().unwrap();
    assert_eq!(
        req(&store, json!({"op": "enqueue", "revert": l0}))["state"],
        "landed"
    );
    let r0 = store.git.ref_commit(MAIN).unwrap().unwrap();

    // Configure a required check so local `enqueue land` stays queued.
    repo.git(&["config", "aigit.preLand", "ci"]);
    let q = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    );
    assert_eq!(q["state"], "queued", "{q}");
    let entry_id = q["entry"].as_i64().unwrap();

    // Peer re-lands v1 (L1) and appends a duplicate revert targeting already-reverted L0 (R_dup).
    let t_v1 = store.git.tree_of(&v1).unwrap();
    let l1 = raw_commit(
        &store,
        &t_v1,
        &[&r0],
        &format!("l1\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
        1_700_000_050,
    );
    let r_dup = raw_commit(
        &store,
        &t_v1,
        &[&l1],
        &format!("dup\n\nAigit-Revert: {l0}\n"),
        1_700_000_051,
    );
    req(
        &store,
        json!({"op": "advance", "commit": r_dup, "shared": true}),
    );

    let queue = req(&store, json!({"op": "queue", "all": true}));
    let item = queue["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry"] == entry_id)
        .unwrap();
    assert_eq!(item["state"], "landed", "{item}");
    let landed: Vec<Value> = req(&store, json!({"op": "events", "since": 0}))["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "landed" && e["change"] == ch)
        .cloned()
        .collect();
    assert_eq!(
        landed.last().unwrap()["data"]["entry"],
        entry_id,
        "{landed:?}"
    );
}

#[test]
fn k08_old_format2_db_without_trunk_main_rebuilds_pending_and_side_branch() {
    let (repo, store, base) = init_one("k08-old-f2");
    let ch_p = "81111111111111111111111111111111";
    let ch_s = "82222222222222222222222222222222";
    let vp = make_ver(&store, &repo, ch_p, &base, &[("p.txt", "p\n")], "vp", false);
    let vs = make_ver(&store, &repo, ch_s, &base, &[("s.txt", "s\n")], "vs", true);
    let tp = store.git.tree_of(&vp).unwrap();
    let ts = store.git.tree_of(&vs).unwrap();
    let lp = raw_commit(
        &store,
        &tp,
        &[&base],
        &format!("lp\n\nAigit-Change: {ch_p}\nAigit-Version: {vp}\n"),
        1_700_000_010,
    );
    let ls = raw_commit(
        &store,
        &ts,
        &[&base],
        &format!("ls\n\nAigit-Change: {ch_s}\nAigit-Version: {vs}\n"),
        1_700_000_011,
    );
    let tm = tree_with(&repo, &base, &[("p.txt", "p\n"), ("s.txt", "s\n")]);
    // Put lp on p1 (pending) and ls on p2 (side-branch known).
    let m = raw_commit(&store, &tm, &[&lp, &ls], "merge", 1_700_000_020);
    repo.git(&["update-ref", MAIN, &m]);

    // Simulate an old format-2 DB that had no `trunk_landings` / `trunk_main` and skipped side-branch.
    {
        let db = rusqlite::Connection::open(repo.dir().join(".git/aigit/state.db")).unwrap();
        db.execute_batch(
            "DROP TABLE IF EXISTS trunk_landings;
             DELETE FROM landings;
             DELETE FROM reverted;
             DELETE FROM meta WHERE key IN ('trunk_main', 'trunk_step');
             PRAGMA user_version = 1185966960;",
        )
        .unwrap();
        db.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES('last_main', ?1)",
            [&m],
        )
        .unwrap();
    }

    let reopened = Store::open(&repo.dir().join(".git")).unwrap();
    // Side-branch known landing `ls` must be recovered immediately.
    let vs_view = req(
        &reopened,
        json!({"op": "changes", "ids": [ch_s], "with": ["landings"]}),
    );
    assert_eq!(vs_view["changes"][0]["landing_count"], 1, "{vs_view}");
    assert_eq!(vs_view["changes"][0]["landings"][0]["main_commit"], ls);

    // Unpublished pending landing `lp` must be promoted when `vp` is published.
    let pub_p = req(
        &reopened,
        json!({"op": "publish", "change": ch_p, "commit": vp}),
    );
    assert_eq!(pub_p["landing_count"], 1, "{pub_p}");
    assert_eq!(pub_p["latest_landed"], true, "{pub_p}");
}

#[test]
fn k09_orphan_root_first_parent_merge_counts_only_new_external_commits() {
    let (_repo, store, base) = init_one("k09-orphan-p1");
    let t_base = store.git.tree_of(&base).unwrap();
    let c1 = raw_commit(&store, &t_base, &[&base], "c1", 1_700_000_010);
    let c2 = raw_commit(&store, &t_base, &[&c1], "c2", 1_700_000_020);
    req(
        &store,
        json!({"op": "advance", "commit": c2, "shared": true}),
    );

    // Orphan root as p1, old main c2 as p2 -> only 2 new commits (orphan + merge).
    let orphan = raw_commit(&store, &t_base, &[], "orphan root", 1_700_000_030);
    let m = raw_commit(
        &store,
        &t_base,
        &[&orphan, &c2],
        "merge orphan",
        1_700_000_040,
    );
    req(
        &store,
        json!({"op": "advance", "commit": m, "shared": true}),
    );

    let advs: Vec<Value> = req(&store, json!({"op": "events", "since": 0}))["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "main_advanced")
        .cloned()
        .collect();
    let last = advs.last().unwrap();
    assert_eq!(last["data"]["rewritten"], false, "{last}");
    assert_eq!(last["data"]["external"], 2, "{last}");
}

#[test]
fn k10_double_land_revert_second_commit_event_matches_table_landing() {
    let (repo, store, base) = init_one("k10-event-sha");
    let ch = "a1111111111111111111111111111111";
    let v1 = make_ver(&store, &repo, ch, &base, &[("a.txt", "v1\n")], "v1", true);
    let t1 = store.git.tree_of(&v1).unwrap();
    let l1 = raw_commit(
        &store,
        &t1,
        &[&base],
        &format!("l1\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
        1_700_000_010,
    );
    let l2 = raw_commit(
        &store,
        &t1,
        &[&base],
        &format!("l2\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
        1_700_000_011,
    );
    let m = raw_commit(&store, &t1, &[&l1, &l2], "merge double", 1_700_000_020);
    req(
        &store,
        json!({"op": "advance", "commit": m, "shared": true}),
    );

    let before_landings = req(
        &store,
        json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
    );
    let recorded = before_landings["changes"][0]["landings"][0]["main_commit"]
        .as_str()
        .unwrap()
        .to_string();
    let other = if recorded == l1 {
        l2.clone()
    } else {
        l1.clone()
    };
    assert_eq!(
        req(&store, json!({"op": "enqueue", "revert": other}))["state"],
        "landed"
    );

    let rev_ev = req(&store, json!({"op": "events", "since": 0}))["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "reverted" && e["change"] == ch)
        .unwrap()
        .clone();
    let after = req(
        &store,
        json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
    );
    let rows = after["changes"][0]["landings"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{after}");
    let rec_row = rows.iter().find(|r| r["main_commit"] == recorded).unwrap();
    let oth_row = rows.iter().find(|r| r["main_commit"] == other).unwrap();
    assert_eq!(rec_row["live"], true, "{after}");
    assert_eq!(oth_row["live"], false, "{after}");
    assert_eq!(rev_ev["data"]["landing"], other, "{rev_ev} vs {after}");
    assert_eq!(
        rev_ev["data"]["main"], oth_row["reverted"],
        "{rev_ev} vs {after}"
    );
}

#[test]
fn k12_single_machine_reland_v1_then_land_v2_effective_base_ignores_reverted() {
    // Variant A: editing same line (line 2) must land cleanly without conflict.
    let (repo, store, base) = init_one("k12-var-a");
    let ch = "c1111111111111111111111111111111";
    let f_v1 = "line 1\nv1-edit\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\n";
    let v1 = make_ver(&store, &repo, ch, &base, &[("f.txt", f_v1)], "v1", true);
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

    // Author syncs to r1 and publishes v2 editing line 2, then v1 is re-landed as L2.
    let f_v2 = "line 1\nv1-refined\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\n";
    let v2 = make_ver(&store, &repo, ch, &r1, &[("f.txt", f_v2)], "v2", true);
    assert_eq!(
        req(
            &store,
            json!({"op": "enqueue", "change": ch, "version": v1})
        )["state"],
        "landed"
    );
    let res = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v2}),
    );
    assert_eq!(res["state"], "landed", "{res}");
    let cur_main = store.git.ref_commit(MAIN).unwrap().unwrap();
    assert_eq!(
        repo.git(&["show", &format!("{cur_main}:f.txt")]),
        f_v2.trim_end()
    );

    // Variant B: editing another line (line 8) keeps line 2 reverted (not silently resurrected).
    let (repo_b, store_b, base_b) = init_one("k12-var-b");
    let ch_b = "c2222222222222222222222222222222";
    let v1b = make_ver(
        &store_b,
        &repo_b,
        ch_b,
        &base_b,
        &[("f.txt", f_v1)],
        "v1",
        true,
    );
    assert_eq!(
        req(
            &store_b,
            json!({"op": "enqueue", "change": ch_b, "version": v1b})
        )["state"],
        "landed"
    );
    let l1b = store_b.git.ref_commit(MAIN).unwrap().unwrap();
    assert_eq!(
        req(&store_b, json!({"op": "enqueue", "revert": l1b}))["state"],
        "landed"
    );
    let r1b = store_b.git.ref_commit(MAIN).unwrap().unwrap();
    let f_v2b = "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nv2-line8\n";
    let v2b = make_ver(
        &store_b,
        &repo_b,
        ch_b,
        &r1b,
        &[("f.txt", f_v2b)],
        "v2b",
        true,
    );
    assert_eq!(
        req(
            &store_b,
            json!({"op": "enqueue", "change": ch_b, "version": v1b})
        )["state"],
        "landed"
    );
    let res_b = req(
        &store_b,
        json!({"op": "enqueue", "change": ch_b, "version": v2b}),
    );
    assert_eq!(res_b["state"], "landed", "{res_b}");
    let main_b = store_b.git.ref_commit(MAIN).unwrap().unwrap();
    assert_eq!(
        repo_b.git(&["show", &format!("{main_b}:f.txt")]),
        f_v2b.trim_end()
    );
}
