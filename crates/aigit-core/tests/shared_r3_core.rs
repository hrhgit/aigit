//! Round-3 kernel landing-record regression tests (`R-01`..`R-13`, `R-22`,
//! `R-24`, `R-33`, `R-34`, `R-44`).
mod common;

use aigit_core::git::MAIN;
use aigit_core::request;
use aigit_core::store::Store;
use common::Repo;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn req(store: &Store, mut body: Value) -> Value {
    body["protocol"] = json!(2);
    request::handle(store, &body).unwrap_or_else(|e| panic!("request {body} failed: {e:?}"))
}

fn req_err(store: &Store, mut body: Value) -> aigit_core::Error {
    body["protocol"] = json!(2);
    request::handle(store, &body).expect_err(&format!("expected error for {body}"))
}

fn events_of(store: &Store, kind: &str) -> Vec<Value> {
    let evs = req(store, json!({"op": "events", "since": 0, "limit": 1000}));
    evs["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == kind)
        .cloned()
        .collect()
}

fn all_events(store: &Store) -> Vec<Value> {
    req(store, json!({"op": "events", "since": 0, "limit": 1000}))["events"]
        .as_array()
        .unwrap()
        .clone()
}

fn commit_file(repo: &Repo, parent: &str, path: &str, content: &str, msg: &str) -> String {
    repo.git(&["checkout", "-q", "-f", "--detach", parent]);
    let full = repo.dir().join(path);
    if let Some(p) = full.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(&full, content).unwrap();
    repo.git(&["add", path]);
    let tree = repo.git(&["write-tree"]);
    repo.git(&["commit-tree", &tree, "-p", parent, "-m", msg])
}

fn commit_tree_parents(repo: &Repo, tree: &str, parents: &[&str], msg: &str) -> String {
    let mut args = vec!["commit-tree", tree];
    for p in parents {
        args.extend(["-p", *p]);
    }
    args.extend(["-m", msg]);
    repo.git(&args)
}

fn make_version(
    _store: &Store,
    repo: &Repo,
    base: &str,
    ch: &str,
    file: &str,
    body: &str,
) -> String {
    commit_file(
        repo,
        base,
        file,
        body,
        &format!("ver {file}\n\nAigit-Change: {ch}\n"),
    )
}

fn init_store(name: &str) -> (Repo, Store, String) {
    let repo = Repo::new(name);
    let base = repo.commit("base");
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    (repo, store, base)
}

fn remove_loose_object(repo: &Repo, sha: &str) {
    let p = repo
        .dir()
        .join(".git/objects")
        .join(&sha[..2])
        .join(&sha[2..]);
    if p.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o644));
        }
        fs::remove_file(&p).unwrap();
    }
}

#[test]
fn r01_and_r33_shared_advance_integrity_parity_between_gix_and_nolib() {
    #[derive(Clone, Copy)]
    enum Case {
        R01MissingBlob,
        R01MissingSubtree,
        T1aMissingFromTreeEmpty,
        T16MissingFromTreeEdit,
        T2aMissingUnchangedBlob,
        T2bMissingUnchangedSubtree,
        T2dCopyMissingFromBlob,
        T3CorruptZlibTail,
    }
    let cases = [
        ("r01_missing_blob", Case::R01MissingBlob, false),
        ("r01_missing_subtree", Case::R01MissingSubtree, false),
        (
            "t1a_missing_from_tree_empty",
            Case::T1aMissingFromTreeEmpty,
            true,
        ),
        (
            "t16_missing_from_tree_edit",
            Case::T16MissingFromTreeEdit,
            true,
        ),
        (
            "t2a_missing_unchanged_blob",
            Case::T2aMissingUnchangedBlob,
            true,
        ),
        (
            "t2b_missing_unchanged_subtree",
            Case::T2bMissingUnchangedSubtree,
            true,
        ),
        (
            "t2d_copy_missing_from_blob",
            Case::T2dCopyMissingFromBlob,
            true,
        ),
        ("t3_corrupt_zlib_tail", Case::T3CorruptZlibTail, true),
    ];

    let build_case = |label: &str, case: Case| -> (Repo, Store, String, String) {
        let repo = Repo::new(label);
        fs::create_dir_all(repo.dir().join("sub")).unwrap();
        fs::write(repo.dir().join("a.txt"), "a\n").unwrap();
        fs::write(repo.dir().join("sub/b.txt"), "b\n").unwrap();
        repo.git(&["add", "."]);
        repo.git(&["commit", "-q", "-m", "c0"]);
        let c0 = repo.git(&["rev-parse", "HEAD"]);
        let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();

        let tip = match case {
            Case::R01MissingBlob => {
                let c1 = commit_file(&repo, &c0, "bad.txt", "secret-blob-payload\n", "c1");
                let c2 = commit_file(&repo, &c1, "toggle.txt", "2\n", "c2");
                let t1 = repo.git(&["rev-parse", &format!("{c1}^{{tree}}")]);
                let c3 = commit_tree_parents(&repo, &t1, &[&c2], "c3");
                let blob = repo.git(&["rev-parse", &format!("{c1}:bad.txt")]);
                remove_loose_object(&repo, &blob);
                c3
            }
            Case::R01MissingSubtree => {
                let c1 = commit_file(&repo, &c0, "badsub/x.txt", "sub-payload\n", "c1");
                let c2 = commit_file(&repo, &c1, "toggle.txt", "2\n", "c2");
                let t1 = repo.git(&["rev-parse", &format!("{c1}^{{tree}}")]);
                let c3 = commit_tree_parents(&repo, &t1, &[&c2], "c3");
                let sub = repo.git(&["rev-parse", &format!("{c1}:badsub")]);
                remove_loose_object(&repo, &sub);
                c3
            }
            Case::T1aMissingFromTreeEmpty => {
                let t0 = repo.git(&["rev-parse", &format!("{c0}^{{tree}}")]);
                let c1 = commit_tree_parents(&repo, &t0, &[&c0], "empty");
                remove_loose_object(&repo, &t0);
                c1
            }
            Case::T16MissingFromTreeEdit => {
                let t0 = repo.git(&["rev-parse", &format!("{c0}^{{tree}}")]);
                let c1 = commit_file(&repo, &c0, "a.txt", "a2\n", "edit");
                remove_loose_object(&repo, &t0);
                c1
            }
            Case::T2aMissingUnchangedBlob => {
                let b_a = repo.git(&["rev-parse", &format!("{c0}:a.txt")]);
                let c1 = commit_file(&repo, &c0, "x.txt", "x\n", "add x");
                remove_loose_object(&repo, &b_a);
                c1
            }
            Case::T2bMissingUnchangedSubtree => {
                let s_sub = repo.git(&["rev-parse", &format!("{c0}:sub")]);
                let c1 = commit_file(&repo, &c0, "x.txt", "x\n", "add x");
                remove_loose_object(&repo, &s_sub);
                c1
            }
            Case::T2dCopyMissingFromBlob => {
                let b_a = repo.git(&["rev-parse", &format!("{c0}:a.txt")]);
                let c1 = commit_file(&repo, &c0, "copy.txt", "a\n", "copy a");
                remove_loose_object(&repo, &b_a);
                c1
            }
            Case::T3CorruptZlibTail => {
                let payload = "0123456789abcdef".repeat(4096);
                let c1 = commit_file(&repo, &c0, "big.bin", &payload, "big");
                let blob = repo.git(&["rev-parse", &format!("{c1}:big.bin")]);
                let p = repo
                    .dir()
                    .join(".git/objects")
                    .join(&blob[..2])
                    .join(&blob[2..]);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o644));
                }
                let mut bytes = fs::read(&p).unwrap();
                let len = bytes.len();
                for b in &mut bytes[len - 20..] {
                    *b ^= 0xff;
                }
                fs::write(&p, bytes).unwrap();
                c1
            }
        };
        (repo, store, c0, tip)
    };

    for (name, case, expect_ok) in cases {
        let (r_lib, s_lib, c0_lib, tip_lib) = build_case(&format!("{name}-lib"), case);
        let (r_git, _s_git_init, c0_git, tip_git) = build_case(&format!("{name}-git"), case);
        let s_git =
            Store::open_with(aigit_core::Git::new(r_git.dir().join(".git")).only_git()).unwrap();

        let res_lib = request::handle(
            &s_lib,
            &json!({"protocol": 2, "op": "advance", "commit": tip_lib, "shared": true}),
        );
        let res_git = request::handle(
            &s_git,
            &json!({"protocol": 2, "op": "advance", "commit": tip_git, "shared": true}),
        );
        assert_eq!(
            res_lib.is_ok(),
            res_git.is_ok(),
            "{name}: gix={res_lib:?} vs nolib={res_git:?}"
        );
        assert_eq!(
            res_lib.is_ok(),
            expect_ok,
            "{name}: expected ok={expect_ok}, got gix={res_lib:?} nolib={res_git:?}"
        );
        if !expect_ok {
            assert_eq!(
                s_lib.git.ref_commit(MAIN).unwrap().as_deref(),
                Some(c0_lib.as_str())
            );
            assert_eq!(
                s_git.git.ref_commit(MAIN).unwrap().as_deref(),
                Some(c0_git.as_str())
            );
        }
        drop(r_lib);
        drop(r_git);
    }
}

#[test]
fn r02_and_r03_init_scans_preexisting_history_and_never_writes_negative_step() {
    let repo = Repo::new("r02-r03");
    let c0 = repo.commit("c0");
    let ch_pre = "11111111111111111111111111111111";
    let v_pre = commit_file(
        &repo,
        &c0,
        "pre.txt",
        "pre\n",
        &format!("v_pre\n\nAigit-Change: {ch_pre}\n"),
    );
    let l_pre = commit_file(
        &repo,
        &c0,
        "pre.txt",
        "pre\n",
        &format!("land pre\n\nAigit-Change: {ch_pre}\nAigit-Version: {v_pre}\n"),
    );
    let c_after = commit_file(&repo, &l_pre, "after.txt", "after\n", "after");
    repo.git(&["update-ref", "refs/heads/main", &c_after]);
    repo.git(&["checkout", "-q", "-f", "main"]);

    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    // R-02: pre-init landing must be promoted on publish with 1 landed event!
    let pub_r = req(
        &store,
        json!({"op": "publish", "change": ch_pre, "commit": v_pre}),
    );
    assert_eq!(pub_r["landing_count"], 1, "{pub_r}");
    assert_eq!(pub_r["latest_landed"], true, "{pub_r}");
    assert_eq!(events_of(&store, "landed").len(), 1);

    // R-03: side-branch merge forking BEFORE `c_after` (at `c0`) must never produce negative steps.
    let side = commit_file(&repo, &c0, "side.txt", "side\n", "side");
    let t_after = repo.git(&["rev-parse", &format!("{c_after}^{{tree}}")]);
    let merged = commit_tree_parents(&repo, &t_after, &[&side, &c_after], "merge");
    let adv = req(
        &store,
        json!({"op": "advance", "commit": merged, "shared": true}),
    );
    assert_eq!(adv["advanced"], true, "{adv}");

    let db = Connection::open(store.dir.join("state.db")).unwrap();
    let min_step: i64 = db
        .query_row("SELECT MIN(step_no) FROM trunk_landings", [], |r| r.get(0))
        .unwrap();
    let trunk_step: i64 = db
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key='trunk_step'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(min_step >= 1, "negative/zero step_no: {min_step}");
    assert!(trunk_step >= 1, "negative/zero trunk_step: {trunk_step}");
}

#[test]
fn r04_and_r05_per_commit_events_on_replacement_and_reverted_main_commit() {
    let (repo, store, c0) = init_store("r04-r05");
    let ch = "22222222222222222222222222222222";
    let v1 = make_version(&store, &repo, &c0, ch, "a.txt", "v1\n");
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    let l1_entry = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    );
    let l1 = l1_entry["candidate"].as_str().unwrap().to_string();

    // Same-reconcile R1(L1) -> L2(v1): net version count stays 1, but landing commit changed L1 -> L2.
    let t0 = repo.git(&["rev-parse", &format!("{c0}^{{tree}}")]);
    let r1 = commit_tree_parents(
        &repo,
        &t0,
        &[&l1],
        &format!("revert l1\n\nAigit-Revert: {l1}\n"),
    );
    let t_v1 = repo.git(&["rev-parse", &format!("{v1}^{{tree}}")]);
    let l2 = commit_tree_parents(
        &repo,
        &t_v1,
        &[&r1],
        &format!("reland v1\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
    );
    req(
        &store,
        json!({"op": "advance", "commit": l2, "shared": true}),
    );

    let evs: Vec<(String, Value)> = all_events(&store)
        .into_iter()
        .filter(|e| matches!(e["kind"].as_str(), Some("landed" | "reverted")))
        .map(|e| (e["kind"].as_str().unwrap().to_string(), e["data"].clone()))
        .collect();
    assert_eq!(
        evs.len(),
        3,
        "expected landed(L1), reverted(L1), landed(L2): {evs:?}"
    );
    assert_eq!(evs[0].0, "landed");
    assert_eq!(evs[0].1["main"], l1);
    assert_eq!(evs[1].0, "reverted");
    assert_eq!(evs[1].1["landing"], l1);
    assert_eq!(evs[1].1["main"], r1);
    assert_eq!(evs[2].0, "landed");
    assert_eq!(evs[2].1["main"], l2);
}

#[test]
fn r06_r11_r12_reopen_on_any_live_landing_loss_known_or_pending() {
    let (repo, store, c0) = init_store("r06-r11-r12");
    let ch = "33333333333333333333333333333333";
    let v1 = make_version(&store, &repo, &c0, ch, "a.txt", "v1\n");
    let v2 = make_version(&store, &repo, &c0, ch, "b.txt", "v2\n");
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    let l1 = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();

    // Bring in a pending landing L2 of unpublished v2 on top of L1, then close as "landed".
    let l2 = commit_file(
        &repo,
        &l1,
        "b.txt",
        "v2\n",
        &format!("pending l2\n\nAigit-Change: {ch}\nAigit-Version: {v2}\n"),
    );
    req(
        &store,
        json!({"op": "advance", "commit": l2, "shared": true}),
    );
    req(
        &store,
        json!({"op": "close", "change": ch, "reason": "landed"}),
    );

    // R-06(1A): reverting pending L2 must reopen `ch` even though L1 is still live and v2 is unpublished!
    let r2 = req(&store, json!({"op": "enqueue", "revert": l2}));
    assert_eq!(r2["state"], "landed", "{r2}");
    let view = req(&store, json!({"op": "changes", "ids": [ch]}));
    assert_eq!(
        view["changes"][0]["state"], "open",
        "R-06(1A) must reopen: {view}"
    );

    // R-09: reverting pending L2 must NOT count as `external: 1` in `main_advanced`!
    let ma = events_of(&store, "main_advanced");
    assert_eq!(
        ma.last().unwrap()["data"]["external"],
        0,
        "R-09 local revert of pending landing must have external=0: {ma:?}"
    );

    // R-11: publish v2, land it (now L1 and L3 both live), close as landed, revert L1 -> must reopen!
    req(&store, json!({"op": "publish", "change": ch, "commit": v2}));
    let l3 = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v2}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    req(
        &store,
        json!({"op": "close", "change": ch, "reason": "landed"}),
    );
    let r1 = req(&store, json!({"op": "enqueue", "revert": l1}));
    assert_eq!(r1["state"], "landed", "{r1}");
    let view2 = req(&store, json!({"op": "changes", "ids": [ch]}));
    assert_eq!(
        view2["changes"][0]["state"], "open",
        "R-11 must reopen even while L3={l3} stays live: {view2}"
    );
}

#[test]
fn r07_encoding_iso_and_utf16_independent_of_git_log_output_encoding() {
    for enc in ["ISO-8859-1", "UTF-16"] {
        let (repo, store, c0) = init_store(&format!("r07-{enc}"));
        repo.git(&["config", "i18n.logOutputEncoding", enc]);
        let ch = "44444444444444444444444444444444";
        let v1 = make_version(&store, &repo, &c0, ch, "u.txt", "u\n");
        req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
        let t_v1 = repo.git(&["rev-parse", &format!("{v1}^{{tree}}")]);
        let msg = format!(
            "café land\n\nAigit-Change: {ch}\nAigit-Version: {v1}\nAigit-Machine: m1 café-host\nAigit-Agent: bot/café-1\n"
        );
        let l1 = Command::new("git")
            .current_dir(repo.dir())
            .env("GIT_AUTHOR_NAME", "René")
            .env("GIT_AUTHOR_EMAIL", "r@e.invalid")
            .env("GIT_COMMITTER_NAME", "René")
            .env("GIT_COMMITTER_EMAIL", "r@e.invalid")
            .args(["commit-tree", &t_v1, "-p", &c0, "-m", &msg])
            .output()
            .unwrap();
        assert!(l1.status.success());
        let l1 = String::from_utf8(l1.stdout).unwrap().trim().to_string();

        // Non-shared advance must reject with `landing_outside` WITHOUT moving main!
        let store_nolib =
            Store::open_with(aigit_core::Git::new(repo.dir().join(".git")).only_git()).unwrap();
        let e = req_err(&store_nolib, json!({"op": "advance", "commit": l1}));
        assert_eq!(e.code, "landing_outside", "{enc}: {e:?}");
        assert_eq!(
            store_nolib.git.ref_commit(MAIN).unwrap().as_deref(),
            Some(c0.as_str())
        );

        // Shared advance must preserve UTF-8 author/machine/agent without U+FFFD!
        let adv = req(
            &store_nolib,
            json!({"op": "advance", "commit": l1, "shared": true}),
        );
        assert_eq!(adv["advanced"], true, "{enc}: {adv}");
        let ch_view = req(
            &store_nolib,
            json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
        );
        let who = &ch_view["changes"][0]["landings"][0]["who"];
        assert_eq!(who["name"], "René", "{enc}: {who}");
        assert_eq!(who["machine"], "café-host", "{enc}: {who}");
        assert_eq!(who["agent"], "bot/café-1", "{enc}: {who}");
    }
}

#[test]
fn r08_rebuild_when_last_main_equals_main_refreshes_stale_conflicts() {
    let (repo, store, c0) = init_store("r08-stale");
    let ch1 = "55555555555555555555555555555555";
    let ch2 = "66666666666666666666666666666666";
    let v1 = make_version(&store, &repo, &c0, ch1, "shared.txt", "line1-a\n");
    let v2 = make_version(&store, &repo, &c0, ch2, "shared.txt", "line1-b\n");
    req(
        &store,
        json!({"op": "publish", "change": ch1, "commit": v1}),
    );
    let l1 = req(
        &store,
        json!({"op": "enqueue", "change": ch1, "version": v1}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    req(
        &store,
        json!({"op": "close", "change": ch1, "reason": "landed"}),
    );
    req(
        &store,
        json!({"op": "publish", "change": ch2, "commit": v2}),
    );

    // Side-branch revert of L1 on main, simulating old binary that moved `last_main` without updating `trunk_landings`.
    let t0 = repo.git(&["rev-parse", &format!("{c0}^{{tree}}")]);
    let r1 = commit_tree_parents(&repo, &t0, &[&l1], &format!("rev\n\nAigit-Revert: {l1}\n"));
    repo.git(&["update-ref", MAIN, &r1]);
    {
        let db = Connection::open(store.dir.join("state.db")).unwrap();
        db.execute("UPDATE meta SET value=?1 WHERE key='last_main'", [&r1])
            .unwrap();
        db.execute("DELETE FROM meta WHERE key='trunk_main'", [])
            .unwrap();
    }
    store.done();
    // Opening read triggers `old == main` FullRebuild -> reopens ch1 AND must refresh conflicts with ch2!
    let view = req(
        &store,
        json!({"op": "changes", "ids": [ch1, ch2], "with": ["conflicts"]}),
    );
    assert_eq!(view["changes"][0]["state"], "open", "{view}");
    assert!(
        view["changes"][0]["conflict_count"].as_i64().unwrap() > 0,
        "R-08 stale conflicts were not refreshed on old==main rebuild: {view}"
    );
}

#[test]
fn r10_r13_r22_r34_r44_single_machine_order_double_land_effective_base_trailers() {
    let (repo, store, c0) = init_store("r10-r13-r22-r34-r44");

    // R-13: same version landed twice -> landing_count 1 -> 2 -> 1 -> 0, separate reverted events.
    let ch = "77777777777777777777777777777777";
    let v1 = make_version(&store, &repo, &c0, ch, "r13.txt", "one\n");
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    let l1 = req(
        &store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    let t1 = repo.git(&["rev-parse", &format!("{l1}^{{tree}}")]);
    let l2 = commit_tree_parents(
        &repo,
        &t1,
        &[&l1],
        &format!("second land\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
    );
    repo.git(&["update-ref", MAIN, &l2]);
    store.done();
    let v_both = req(&store, json!({"op": "changes", "ids": [ch]}));
    assert_eq!(v_both["changes"][0]["landing_count"], 2, "R-13: {v_both}");
    assert_eq!(
        v_both["changes"][0]["latest_landed"], true,
        "R-13: {v_both}"
    );

    let rev2 = req(&store, json!({"op": "enqueue", "revert": l2}));
    assert_eq!(rev2["state"], "landed", "{rev2}");
    let v_one = req(&store, json!({"op": "changes", "ids": [ch]}));
    assert_eq!(
        v_one["changes"][0]["landing_count"], 1,
        "R-13 after R2: {v_one}"
    );
    assert_eq!(
        v_one["changes"][0]["latest_landed"], true,
        "R-13 after R2: {v_one}"
    );

    let rev1 = req(&store, json!({"op": "enqueue", "revert": l1}));
    assert_eq!(rev1["state"], "landed", "{rev1}");
    let v_zero = req(&store, json!({"op": "changes", "ids": [ch]}));
    assert_eq!(
        v_zero["changes"][0]["landing_count"], 0,
        "R-13 after R1: {v_zero}"
    );
    assert_eq!(
        v_zero["changes"][0]["latest_landed"], false,
        "R-13 after R1: {v_zero}"
    );
    let revs: Vec<String> = events_of(&store, "reverted")
        .into_iter()
        .map(|e| e["data"]["landing"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        revs,
        vec![l2.clone(), l1.clone()],
        "R-13 reverted events: {revs:?}"
    );

    // R-10(1): multi-commit forward sync with landed(L_a) BEFORE reverted(L_b) preserves trunk order.
    let cur = store.git.ref_commit(MAIN).unwrap().unwrap();
    let ch_a = "88888888888888888888888888888888";
    let ch_b = "99999999999999999999999999999999";
    let va = make_version(&store, &repo, &cur, ch_a, "a10.txt", "a\n");
    let vb = make_version(&store, &repo, &cur, ch_b, "b10.txt", "b\n");
    req(
        &store,
        json!({"op": "publish", "change": ch_a, "commit": va}),
    );
    req(
        &store,
        json!({"op": "publish", "change": ch_b, "commit": vb}),
    );
    let lb = req(
        &store,
        json!({"op": "enqueue", "change": ch_b, "version": vb}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    let la = commit_file(
        &repo,
        &lb,
        "a10.txt",
        "a\n",
        &format!("land a\n\nAigit-Change: {ch_a}\nAigit-Version: {va}\n"),
    );
    let rb = commit_file(
        &repo,
        &la,
        "b10.txt",
        "",
        &format!("rev b\n\nAigit-Revert: {lb}\n"),
    );
    let seq_before = all_events(&store).last().unwrap()["seq"].as_i64().unwrap();
    repo.git(&["update-ref", MAIN, &rb]);
    store.done();
    req(&store, json!({"op": "main"}));
    let step_evs: Vec<String> = all_events(&store)
        .into_iter()
        .filter(|e| e["seq"].as_i64().unwrap() > seq_before)
        .filter(|e| matches!(e["kind"].as_str(), Some("landed" | "reverted")))
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        step_evs,
        vec!["landed", "reverted"],
        "R-10(1) trunk order: {step_evs:?}"
    );

    // R-22: high seq v2 lands first, low seq v1 lands second -> effective_base picks v1 (trunk order).
    let base22 = store.git.ref_commit(MAIN).unwrap().unwrap();
    let ch22 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let v22_1 = make_version(&store, &repo, &base22, ch22, "f22.txt", "v1\n");
    let v22_2 = make_version(&store, &repo, &base22, ch22, "f22.txt", "v2\n");
    req(
        &store,
        json!({"op": "publish", "change": ch22, "commit": v22_1}),
    );
    req(
        &store,
        json!({"op": "publish", "change": ch22, "commit": v22_2}),
    );
    let l22_2 = req(
        &store,
        json!({"op": "enqueue", "change": ch22, "version": v22_2}),
    )["candidate"]
        .as_str()
        .unwrap()
        .to_string();
    let l22_1 = commit_file(
        &repo,
        &l22_2,
        "f22.txt",
        "v1\n",
        &format!("land v1 after v2\n\nAigit-Change: {ch22}\nAigit-Version: {v22_1}\n"),
    );
    repo.git(&["update-ref", MAIN, &l22_1]);
    store.done();
    let v22_3 = make_version(&store, &repo, &base22, ch22, "f22.txt", "v3\n");
    req(
        &store,
        json!({"op": "publish", "change": ch22, "commit": v22_3}),
    );
    let r22 = req(
        &store,
        json!({"op": "enqueue", "change": ch22, "version": v22_3}),
    );
    assert_eq!(
        r22["state"], "landed",
        "R-22 must land cleanly without conflict: {r22}"
    );

    // R-34: mixed trailers & empty trailers are Outside and counted as external=1.
    let base34 = store.git.ref_commit(MAIN).unwrap().unwrap();
    let ch34 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let v34 = make_version(&store, &repo, &base34, ch34, "f34.txt", "x\n");
    req(
        &store,
        json!({"op": "publish", "change": ch34, "commit": v34}),
    );
    let mixed = commit_file(
        &repo,
        &base34,
        "m1.txt",
        "1\n",
        &format!("mixed\n\nAigit-Change: {ch34}\nAigit-Version: {v34}\nAigit-Revert: {la}\n"),
    );
    let empty_rev = commit_file(
        &repo,
        &mixed,
        "m2.txt",
        "2\n",
        &format!("empty rev\n\nAigit-Change: {ch34}\nAigit-Version: {v34}\nAigit-Revert: \n"),
    );
    let empty_rb = commit_file(
        &repo,
        &empty_rev,
        "m3.txt",
        "3\n",
        &format!("empty rb\n\nAigit-Change: {ch34}\nAigit-Version: {v34}\nAigit-Rollback: \n"),
    );
    // R-44: non-shared advance reports landing_outside commits newest-first!
    let err44 = req_err(&store, json!({"op": "advance", "commit": empty_rb}));
    assert_eq!(err44.code, "landing_outside", "{err44:?}");
    let commits44: Vec<&str> = err44.data["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        commits44,
        vec![empty_rb.as_str(), empty_rev.as_str(), mixed.as_str()],
        "R-44 newest-first order"
    );

    // Shared advance treats all 3 malformed commits as Outside (`external == 3`, ch34 not landed, la still live).
    req(
        &store,
        json!({"op": "advance", "commit": empty_rb, "shared": true}),
    );
    let ma34 = events_of(&store, "main_advanced").pop().unwrap();
    assert_eq!(ma34["data"]["external"], 3, "R-34 external count: {ma34}");
    let view34 = req(&store, json!({"op": "changes", "ids": [ch34, ch_a]}));
    assert_eq!(
        view34["changes"][0]["landing_count"], 0,
        "R-34 ch34 must not land: {view34}"
    );
    assert_eq!(
        view34["changes"][1]["landing_count"], 1,
        "R-34 la must stay live: {view34}"
    );
}

#[test]
fn r24_online_partial_clone_refuses_missing_objects_without_lazy_fetch() {
    let origin = Repo::new("r24-origin");
    let bare = origin.root.join("origin.git");
    let run_git = |cwd: &Path, args: &[&str]| {
        let out = Command::new("git")
            .current_dir(cwd)
            .env("HOME", &origin.root)
            .env("GIT_CONFIG_GLOBAL", origin.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_git(
        &origin.root,
        &["init", "--bare", "-q", bare.to_str().unwrap()],
    );
    run_git(&bare, &["config", "uploadpack.allowfilter", "true"]);
    let work = origin.root.join("work");
    run_git(
        &origin.root,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    fs::write(work.join("a.txt"), "base\n").unwrap();
    run_git(&work, &["add", "a.txt"]);
    run_git(&work, &["commit", "-q", "-m", "c0"]);
    let c0 = run_git(&work, &["rev-parse", "HEAD"]);
    fs::write(work.join("b.txt"), "second\n").unwrap();
    run_git(&work, &["add", "b.txt"]);
    run_git(&work, &["commit", "-q", "-m", "c1"]);
    let c1 = run_git(&work, &["rev-parse", "HEAD"]);
    let blob_b = run_git(&work, &["rev-parse", &format!("{c1}:b.txt")]);
    run_git(&work, &["push", "-q", "origin", "HEAD:refs/heads/main"]);

    for filter in ["blob:none", "tree:0"] {
        let partial = origin
            .root
            .join(format!("partial-{}", filter.replace(':', "-")));
        let url = format!("file://{}", bare.display());
        run_git(
            &origin.root,
            &[
                "clone",
                "-q",
                "--bare",
                &format!("--filter={filter}"),
                &url,
                partial.to_str().unwrap(),
            ],
        );
        run_git(&partial, &["update-ref", "refs/heads/main", &c0]);
        let store = Store::init(&partial, &partial, Some("main")).unwrap();
        let err = req_err(
            &store,
            json!({"op": "advance", "commit": c1, "shared": true}),
        );
        assert_eq!(err.code, "git", "{filter}: {err:?}");
        assert_eq!(
            store.git.ref_commit(MAIN).unwrap().as_deref(),
            Some(c0.as_str())
        );
        // Confirm blob_b was NOT lazily fetched into the partial clone!
        let check = Command::new("git")
            .current_dir(&partial)
            .env("GIT_NO_LAZY_FETCH", "1")
            .args(["cat-file", "-e", &blob_b])
            .status()
            .unwrap();
        assert!(
            !check.success(),
            "R-24 {filter}: lazy fetch pulled missing blob {blob_b}!"
        );
    }
}
