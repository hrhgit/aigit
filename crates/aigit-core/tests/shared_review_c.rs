//! Regression tests for review findings K-13..K-15, K-17, K-24, K-25,
//! K-26(1), and K-28 (split from `shared_review_b.rs`).
mod common;

use aigit_core::git::MAIN;
use aigit_core::request;
use aigit_core::store::Store;
use common::{How, Repo, library_is_off};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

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

fn remove_loose_object(git_dir: &Path, sha: &str) {
    let obj = git_dir.join("objects").join(&sha[..2]).join(&sha[2..]);
    assert!(obj.exists(), "expected loose object {}", obj.display());
    fs::remove_file(obj).unwrap();
}

#[test]
fn k13_shared_advance_rejects_missing_side_branch_commit_without_moving_main() {
    let (repo, store, base) = init_one("k13-missing-commit");
    let t_base = store.git.tree_of(&base).unwrap();
    let p1 = raw_commit(&store, &t_base, &[&base], "p1", 1_700_000_010);
    let side1 = raw_commit(&store, &t_base, &[&base], "side1", 1_700_000_011);
    let side2 = raw_commit(&store, &t_base, &[&side1], "side2", 1_700_000_012);
    let m = raw_commit(&store, &t_base, &[&p1, &side2], "merge", 1_700_000_020);

    remove_loose_object(&repo.dir().join(".git"), &side1);
    let err = req_err(
        &store,
        json!({"op": "advance", "commit": m, "shared": true}),
    );
    assert_eq!(err.code, "git", "{err:?}");
    assert_eq!(
        store.git.ref_commit(MAIN).unwrap().as_deref(),
        Some(base.as_str())
    );
    let ok = req(&store, json!({"op": "main"}));
    assert_eq!(ok["main"], base);
}

#[test]
fn k14_shared_advance_rejects_missing_tree_and_missing_blob_without_moving_main() {
    let (repo_t, store_t, base_t) = init_one("k14-missing-tree");
    let tree = tree_with(&repo_t, &base_t, &[("new.txt", "hello-tree\n")]);
    let c_tree = raw_commit(&store_t, &tree, &[&base_t], "new tree", 1_700_000_010);
    remove_loose_object(&repo_t.dir().join(".git"), &tree);
    let err = req_err(
        &store_t,
        json!({"op": "advance", "commit": c_tree, "shared": true}),
    );
    assert_eq!(err.code, "git", "{err:?}");
    assert_eq!(
        store_t.git.ref_commit(MAIN).unwrap().as_deref(),
        Some(base_t.as_str())
    );

    let (repo_b, store_b, base_b) = init_one("k14-missing-blob");
    let tree_b = tree_with(
        &repo_b,
        &base_b,
        &[("blob.txt", "unique-missing-blob-k14\n")],
    );
    let blob_sha = repo_b.git(&["rev-parse", &format!("{tree_b}:blob.txt")]);
    let c_blob = raw_commit(&store_b, &tree_b, &[&base_b], "new blob", 1_700_000_010);
    remove_loose_object(&repo_b.dir().join(".git"), &blob_sha);
    let err = req_err(
        &store_b,
        json!({"op": "advance", "commit": c_blob, "shared": true}),
    );
    assert_eq!(err.code, "git", "{err:?}");
    assert_eq!(
        store_b.git.ref_commit(MAIN).unwrap().as_deref(),
        Some(base_b.as_str())
    );
}

#[test]
fn k15_gpg_signature_display_config_does_not_break_git_history_queries() {
    let (repo, store, base) = init_one("k15-gpgsig");
    let tree = store.git.tree_of(&base).unwrap();
    let raw = format!(
        "tree {tree}\nparent {base}\nauthor Alice <a@example.invalid> 1700000010 +0000\n\
         committer Alice <a@example.invalid> 1700000010 +0000\n\
         gpgsig -----BEGIN PGP SIGNATURE-----\n \n fake\n -----END PGP SIGNATURE-----\n\n\
         signed commit\n"
    );
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(repo.dir())
        .args(["hash-object", "-t", "commit", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(raw.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let sig_commit = String::from_utf8(out.stdout).unwrap().trim().to_string();

    repo.git(&["config", "log.showSignature", "true"]);
    let prog = repo.open(How::Program);
    let commits = prog.range_commits(Some(&base), &sig_commit).unwrap();
    assert_eq!(commits.len(), 1, "{commits:?}");
    assert_eq!(commits[0].id, sig_commit, "{commits:?}");
    assert_eq!(
        prog.config("log.showSignature").unwrap().as_deref(),
        Some("true")
    );

    let adv = req(
        &store,
        json!({"op": "advance", "commit": sig_commit, "shared": true}),
    );
    assert_eq!(adv["advanced"], true, "{adv}");
}

#[test]
fn k17_nolib_merges_and_lca_do_not_explode_git_spawns() {
    let repo = Repo::new("k17-nolib-spawns");
    let c0 = repo.commit("c0");
    let mut tip = c0.clone();
    for i in 0..30 {
        let side = repo.git(&[
            "commit-tree",
            &repo.git(&["rev-parse", &format!("{tip}^{{tree}}")]),
            "-p",
            &tip,
            "-m",
            &format!("s{i}"),
        ]);
        tip = repo.git(&[
            "commit-tree",
            &repo.git(&["rev-parse", &format!("{tip}^{{tree}}")]),
            "-p",
            &tip,
            "-p",
            &side,
            "-m",
            &format!("m{i}"),
        ]);
    }
    let prog = repo.open(How::Program);
    let before = prog.started();
    let batches = prog.step_batches(None, &tip).unwrap();
    let spawns_batches = prog.started() - before;
    assert_eq!(batches.len(), 31);
    assert!(
        spawns_batches <= 4,
        "step_batches over 30 merges spawned {spawns_batches} git processes (expected <= 4)"
    );

    let b1 = prog.started();
    let lca1 = prog.first_parent_lca(&tip, &c0).unwrap();
    let s1 = prog.started() - b1;
    let b2 = prog.started();
    let lca2 = prog.first_parent_lca(&tip, &c0).unwrap();
    let s2 = prog.started() - b2;
    assert_eq!(lca1, lca2);
    assert!(s1 > 0);
    assert_eq!(s2, 0, "second first_parent_lca call should hit cache");
}

#[test]
fn k24_rollback_across_clean_double_land_reverts_both_commits() {
    let (repo, store, base) = init_one("k24-double-rb");
    let ch = "d1111111111111111111111111111111";
    let v1 = make_ver(&store, &repo, ch, &base, &[("a.txt", "v1\n")], "v1", true);
    let t1 = store.git.tree_of(&v1).unwrap();
    let l_a = raw_commit(
        &store,
        &t1,
        &[&base],
        &format!("la\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
        1_700_000_010,
    );
    let l_b = raw_commit(
        &store,
        &t1,
        &[&base],
        &format!("lb\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
        1_700_000_011,
    );
    let m = raw_commit(&store, &t1, &[&l_a, &l_b], "merge double", 1_700_000_020);
    req(
        &store,
        json!({"op": "advance", "commit": m, "shared": true}),
    );

    let rb = req(
        &store,
        json!({"op": "enqueue", "to": base, "expect": {"main": m}}),
    );
    assert_eq!(rb["state"], "landed", "{rb}");
    assert_eq!(
        req_err(&store, json!({"op": "enqueue", "revert": l_a})).code,
        "reverted"
    );
    assert_eq!(
        req_err(&store, json!({"op": "enqueue", "revert": l_b})).code,
        "reverted"
    );
}

#[test]
fn k25_empty_version_trailer_ignored_and_same_batch_double_revert_not_external() {
    let (repo, store, base) = init_one("k25-trailers");
    let ch = "e1111111111111111111111111111111";
    let t_base = store.git.tree_of(&base).unwrap();
    let bad = raw_commit(
        &store,
        &t_base,
        &[&base],
        &format!("empty ver\n\nAigit-Change: {ch}\nAigit-Version: \nAigit-Machine: m\n"),
        1_700_000_010,
    );
    req(
        &store,
        json!({"op": "advance", "commit": bad, "shared": true}),
    );
    let cnt: i64 = rusqlite::Connection::open(repo.dir().join(".git/aigit/state.db"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM trunk_landings WHERE main_commit=?1",
            [&bad],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cnt, 0, "empty Aigit-Version must not enter trunk_landings");

    let v1 = make_ver(&store, &repo, ch, &bad, &[("a.txt", "v1\n")], "v1", true);
    let t1 = store.git.tree_of(&v1).unwrap();
    let l1 = raw_commit(
        &store,
        &t1,
        &[&bad],
        &format!("l1\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
        1_700_000_020,
    );
    let r1 = raw_commit(
        &store,
        &t_base,
        &[&l1],
        &format!("r1\n\nAigit-Revert: {l1}\n"),
        1_700_000_021,
    );
    let r2 = raw_commit(
        &store,
        &t_base,
        &[&l1],
        &format!("r2\n\nAigit-Revert: {l1}\n"),
        1_700_000_022,
    );
    let s = raw_commit(&store, &t_base, &[&r1, &r2], "sub", 1_700_000_023);
    let m = raw_commit(&store, &t_base, &[&bad, &s], "merge", 1_700_000_024);
    req(
        &store,
        json!({"op": "advance", "commit": m, "shared": true}),
    );
    let adv = req(&store, json!({"op": "events", "since": 0}))["events"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|e| e["kind"] == "main_advanced")
        .unwrap()
        .clone();
    assert_eq!(adv["data"]["external"], 2, "{adv}");
}

#[test]
fn k26_shared_advance_settling_queued_entry_deletes_cand_ref() {
    let (repo, store, base) = init_one("k26-cand-ref");
    let ch = "f1111111111111111111111111111111";
    let v1 = make_ver(&store, &repo, ch, &base, &[("a.txt", "v1\n")], "v1", true);
    repo.git(&["config", "aigit.preLand", "ci"]);
    let q = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    );
    let id = q["entry"].as_i64().unwrap();
    let cand_ref = format!("refs/aigit/cand/{id}");
    assert!(store.git.ref_commit(&cand_ref).unwrap().is_some());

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
    assert!(
        store.git.ref_commit(&cand_ref).unwrap().is_none(),
        "cand ref {cand_ref} must be deleted after settle"
    );
}

#[test]
fn k28_actor_trailing_spaces_match_between_library_and_program() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("k28-actor");
    let base = repo.commit("base");
    let tree = repo.git(&["rev-parse", &format!("{base}^{{tree}}")]);
    let raw = format!(
        "tree {tree}\nparent {base}\nauthor Alice   <a@b.c> 1700000008 +0000\n\
         committer Alice   <a@b.c> 1700000008 +0000\n\ntrailing spaces\n"
    );
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(repo.dir())
        .args(["hash-object", "-t", "commit", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(raw.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let sha = String::from_utf8(out.stdout).unwrap().trim().to_string();

    let (lib, prog) = (repo.open(How::Library), repo.open(How::Program));
    assert_eq!(
        lib.range_commits(Some(&base), &sha).unwrap(),
        prog.range_commits(Some(&base), &sha).unwrap()
    );
    assert_eq!(
        lib.range_commits(Some(&base), &sha).unwrap()[0].author.name,
        "Alice"
    );
}

#[test]
fn k05_same_batch_double_revert_is_parent_order_independent() {
    for (name, swap) in [("k05-r1-r2", false), ("k05-r2-r1", true)] {
        let (repo, store, base) = init_one(name);
        let ch = "51111111111111111111111111111111";
        let v1 = make_ver(&store, &repo, ch, &base, &[("a.txt", "v1\n")], "v1", true);
        assert_eq!(
            req(
                &store,
                json!({"op": "enqueue", "change": ch, "version": v1})
            )["state"],
            "landed"
        );
        let l_old = store.git.ref_commit(MAIN).unwrap().unwrap();
        let t_base = store.git.tree_of(&base).unwrap();
        let t_v1 = store.git.tree_of(&v1).unwrap();

        let rev_msg = format!("rev\n\nAigit-Revert: {l_old}\n");
        let r1 = raw_commit(&store, &t_base, &[&l_old], &rev_msg, 1_700_000_020);
        let l_new = raw_commit(
            &store,
            &t_v1,
            &[&l_old],
            &format!("reland\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
            1_700_000_021,
        );
        let r2 = raw_commit(&store, &t_base, &[&l_new], &rev_msg, 1_700_000_022);
        let s_parents = if swap {
            [r2.as_str(), r1.as_str()]
        } else {
            [r1.as_str(), r2.as_str()]
        };
        let s = raw_commit(&store, &t_base, &s_parents, "s", 1_700_000_030);
        let m = raw_commit(&store, &t_base, &[&l_old, &s], "m", 1_700_000_040);

        req(
            &store,
            json!({"op": "advance", "commit": m, "shared": true}),
        );
        // Pure commit-level: both r1 and r2 revert `l_old`, leaving `l_new` live
        // identically regardless of merge parent order.
        let c = &req(
            &store,
            json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
        )["changes"][0];
        assert_eq!(c["landing_count"], 1, "{name}: {c}");
        assert_eq!(c["latest_landed"], true, "{name}: {c}");
        assert_eq!(c["last_landing"]["main_commit"], l_new, "{name}: {c}");
        let old_row = c["landings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["main_commit"] == l_old)
            .unwrap();
        assert_eq!(old_row["live"], false, "{name}: {c}");

        // Reverting `l_new` too leaves 0 live landings in either parent order.
        assert_eq!(
            req(&store, json!({"op": "enqueue", "revert": l_new}))["state"],
            "landed"
        );
        let c2 = &req(&store, json!({"op": "changes", "ids": [ch]}))["changes"][0];
        assert_eq!(c2["landing_count"], 0, "{name}: {c2}");
        assert_eq!(c2["latest_landed"], false, "{name}: {c2}");
    }
}
