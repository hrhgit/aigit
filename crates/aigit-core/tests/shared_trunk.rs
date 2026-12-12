//! Library-level tests for multi-machine shared trunk kernel primitives:
//! `advance(shared: true)`, reachable step-batch landing recognition,
//! pending landings promoted on `publish`, `q1` double-land revert rules,
//! `verdict` targeting side-branch commits, and `effective_base` across merges.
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

fn publish_ver(
    store: &Store,
    repo: &Repo,
    change: &str,
    base: &str,
    file: &str,
    content: &str,
    title: &str,
) -> String {
    publish_ver_with(store, repo, change, base, (file, content), title, "")
}

/// `publish_ver` with extra trailer lines (each ending in `\n`) after `Aigit-Change`.
fn publish_ver_with(
    store: &Store,
    repo: &Repo,
    change: &str,
    base: &str,
    (file, content): (&str, &str),
    title: &str,
    trailers: &str,
) -> String {
    let tree = tree_with(repo, base, &[(file, content)]);
    let msg = format!("{title}\n\nAigit-Change: {change}\n{trailers}");
    let commit = store
        .git
        .commit_tree(&tree, &[base], &msg, &store.git.ident(), 1_700_000_000)
        .unwrap();
    repo.git(&["update-ref", &format!("refs/aigit/v/{commit}"), &commit]);
    let r = req(
        store,
        json!({"op": "publish", "change": change, "commit": commit}),
    );
    assert_eq!(r["added"], json!(true), "{r}");
    commit
}

fn init_pair(name: &str) -> (Repo, Store, Repo, Store, String) {
    let a_repo = Repo::new(&format!("{name}-a"));
    fs::write(a_repo.dir().join("base.txt"), "base\n").unwrap();
    a_repo.git(&["add", "base.txt"]);
    a_repo.git(&["commit", "-q", "-m", "init"]);
    let base = a_repo.git(&["rev-parse", "HEAD"]);
    let a_store = Store::init(&a_repo.dir().join(".git"), &a_repo.dir(), Some("main")).unwrap();

    let b_repo = Repo::new(&format!("{name}-b"));
    b_repo.git(&[
        "fetch",
        "-q",
        a_repo.dir().to_str().unwrap(),
        "refs/heads/main:refs/remotes/a/main",
    ]);
    b_repo.git(&["checkout", "-q", "-B", "main", "refs/remotes/a/main"]);
    let b_store = Store::init(&b_repo.dir().join(".git"), &b_repo.dir(), Some("main")).unwrap();
    assert_eq!(
        b_store.git.ref_commit(MAIN).unwrap().as_deref(),
        Some(base.as_str())
    );
    (a_repo, a_store, b_repo, b_store, base)
}

fn fetch_ref(dst: &Repo, src: &Repo, src_ref: &str, dst_ref: &str) -> String {
    dst.git(&[
        "fetch",
        "-q",
        src.dir().to_str().unwrap(),
        &format!("{src_ref}:{dst_ref}"),
    ]);
    dst.git(&["rev-parse", dst_ref])
}

#[test]
fn shared_advance_fast_forward_and_error_contracts() {
    let (a_repo, a_store, b_repo, b_store, base) = init_pair("core-ff");
    let ch = "11111111111111111111111111111111";
    let v1 = publish_ver(&b_store, &b_repo, ch, &base, "b.txt", "from-b\n", "b1");
    let enq = req(
        &b_store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    );
    assert_eq!(enq["state"], "landed", "{enq}");
    let b_main = b_store.git.ref_commit(MAIN).unwrap().unwrap();

    let fetched = fetch_ref(&a_repo, &b_repo, MAIN, "refs/remotes/b/main");
    let _ = fetch_ref(
        &a_repo,
        &b_repo,
        &format!("refs/aigit/v/{v1}"),
        "refs/remotes/b/v1",
    );
    assert_eq!(fetched, b_main);

    // Without `shared`: rejected with `landing_outside`.
    let err = req_err(&a_store, json!({"op": "advance", "commit": fetched}));
    assert_eq!(err.code, "landing_outside");

    // `shared: true` + `merge: true` rejected with `usage`.
    let err = req_err(
        &a_store,
        json!({"op": "advance", "commit": fetched, "shared": true, "merge": true}),
    );
    assert_eq!(err.code, "usage");

    // Wrong `expect.main` -> `changed`.
    let err = req_err(
        &a_store,
        json!({"op": "advance", "commit": fetched, "shared": true, "expect": {"main": "0".repeat(40)}}),
    );
    assert_eq!(err.code, "changed");

    // Publish version first, then `advance(shared: true)`.
    req(
        &a_store,
        json!({"op": "publish", "change": ch, "commit": v1}),
    );
    let adv = req(
        &a_store,
        json!({"op": "advance", "commit": fetched, "shared": true, "expect": {"main": base}}),
    );
    assert_eq!(adv["advanced"], true);
    assert_eq!(adv["merged"], false);
    assert_eq!(adv["main"], b_main);

    // Idempotent repeat.
    let again = req(
        &a_store,
        json!({"op": "advance", "commit": fetched, "shared": true}),
    );
    assert_eq!(again["advanced"], false);
    assert_eq!(again["merged"], false);

    // Non-descendant rejected with `not_fast_forward`.
    let side_tree = tree_with(&a_repo, &base, &[("other.txt", "side\n")]);
    let side = a_store
        .git
        .commit_tree(
            &side_tree,
            &[&base],
            "side",
            &a_store.git.ident(),
            1_700_000_050,
        )
        .unwrap();
    let err = req_err(
        &a_store,
        json!({"op": "advance", "commit": side, "shared": true}),
    );
    assert_eq!(err.code, "not_fast_forward");
    assert_eq!(err.data["main"], b_main);
}

#[test]
fn side_branch_merge_keeps_landings_verdict_targets_and_effective_base() {
    let (a_repo, a_store, b_repo, b_store, base) = init_pair("core-side");
    let ch_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let ch_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    // A lands vA1 (part 1 of ch_a).
    let va1 = publish_ver(&a_store, &a_repo, ch_a, &base, "a1.txt", "a1\n", "a1");
    let ea = req(
        &a_store,
        json!({"op": "enqueue", "change": ch_a, "version": va1}),
    );
    assert_eq!(ea["state"], "landed");
    let a_main = a_store.git.ref_commit(MAIN).unwrap().unwrap();

    // B lands vB1 on b.txt.
    let vb1 = publish_ver(&b_store, &b_repo, ch_b, &base, "b1.txt", "b1\n", "b1");
    let eb = req(
        &b_store,
        json!({"op": "enqueue", "change": ch_b, "version": vb1}),
    );
    assert_eq!(eb["state"], "landed");
    let b_main = b_store.git.ref_commit(MAIN).unwrap().unwrap();

    // Fetch B into A, construct merge commit M with first-parent=b_main, second-parent=a_main.
    fetch_ref(&a_repo, &b_repo, MAIN, "refs/remotes/b/main");
    fetch_ref(
        &a_repo,
        &b_repo,
        &format!("refs/aigit/v/{vb1}"),
        "refs/remotes/b/vb1",
    );
    let m_tree = tree_with(&a_repo, &base, &[("a1.txt", "a1\n"), ("b1.txt", "b1\n")]);
    let m = a_store
        .git
        .commit_tree(
            &m_tree,
            &[&b_main, &a_main],
            "merge a into b",
            &a_store.git.ident(),
            1_700_000_100,
        )
        .unwrap();

    let adv = req(
        &a_store,
        json!({"op": "advance", "commit": m, "shared": true}),
    );
    assert_eq!(adv["advanced"], true);
    assert_eq!(adv["merged"], false);

    // A's landing on the 2nd parent stays live; no rewrite; no duplicate `landed` event.
    let ch_view = req(
        &a_store,
        json!({"op": "changes", "ids": [ch_a], "with": ["landings"]}),
    );
    assert_eq!(ch_view["changes"][0]["landing_count"], 1, "{ch_view}");
    assert_eq!(ch_view["changes"][0]["landings"][0]["main_commit"], a_main);
    let evs = req(&a_store, json!({"op": "events", "since": 0}));
    let main_advs: Vec<&Value> = evs["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "main_advanced")
        .collect();
    assert_eq!(main_advs.last().unwrap()["data"]["rewritten"], false);
    let landed_a_count = evs["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "landed" && e["change"] == ch_a)
        .count();
    assert_eq!(landed_a_count, 1);

    // Side-branch commit `a_main` is still a valid verdict target.
    let v_res = req(
        &a_store,
        json!({"op": "verdict", "by": "ci", "commit": a_main, "decision": "pass"}),
    );
    assert_eq!(v_res["commit"], a_main);

    // Pending landing for ch_b promotes immediately when vb1 is published later.
    let pub_b = req(
        &a_store,
        json!({"op": "publish", "change": ch_b, "commit": vb1}),
    );
    assert_eq!(pub_b["landing_count"], 1, "{pub_b}");
    assert_eq!(pub_b["latest_landed"], true, "{pub_b}");

    // `merge` with `change = ch_a` based on old `base` uses `effective_base` (a1.txt already landed).
    let va2_tree = tree_with(&a_repo, &base, &[("a1.txt", "a1\n"), ("a2.txt", "a2\n")]);
    let m_res = req(
        &a_store,
        json!({"op": "merge", "change": ch_a, "tree": va2_tree, "base": base}),
    );
    assert_eq!(m_res["conflicts"], json!([]), "{m_res}");
}

fn listed_landings(store: &Store, ch: &str) -> Vec<(String, Value)> {
    let view = req(
        store,
        json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
    );
    view["changes"][0]["landings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["main_commit"].as_str().unwrap().to_string(),
                l["reverted"].clone(),
            )
        })
        .collect()
}

// B lands its own change, rolls it back (yielding to A), then takes a shared
// merge whose first parent is A's trunk: B's landing and its rollback now sit
// in one step. B landed it (its `Aigit-Machine`), so B had it live and keeps
// listing it as reverted; A never had it live, so A leaves it out.
#[test]
fn own_landing_rolled_back_then_merged_stays_listed_where_it_was_live() {
    let (a_repo, a_store, b_repo, b_store, base) = init_pair("core-yield");
    let ch_a = "a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0";
    let ch_b = "b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0";
    let va = publish_ver(&a_store, &a_repo, ch_a, &base, "x.txt", "from-a\n", "a");
    req(
        &a_store,
        json!({"op": "enqueue", "change": ch_a, "version": va}),
    );
    let l_a = a_store.git.ref_commit(MAIN).unwrap().unwrap();

    let b_machine = req(&b_store, json!({"op": "main", "on_disk": true}))["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let vb = publish_ver_with(
        &b_store,
        &b_repo,
        ch_b,
        &base,
        ("x.txt", "from-b\n"),
        "b",
        &format!("Aigit-Machine: {b_machine} b-box\n"),
    );
    req(
        &b_store,
        json!({"op": "enqueue", "change": ch_b, "version": vb}),
    );
    let l_b = b_store.git.ref_commit(MAIN).unwrap().unwrap();
    let yielded = req(
        &b_store,
        json!({"op": "enqueue", "to": base, "expect": {"main": l_b}, "message": "yield"}),
    );
    assert_eq!(yielded["state"], "landed", "{yielded}");
    let r_b = b_store.git.ref_commit(MAIN).unwrap().unwrap();
    assert_eq!(listed_landings(&b_store, ch_b), [(l_b.clone(), json!(r_b))]);

    fetch_ref(&b_repo, &a_repo, MAIN, "refs/remotes/a/main");
    let m = b_store
        .git
        .commit_tree(
            &b_store.git.tree_of(&l_a).unwrap(),
            &[&l_a, &r_b],
            "merge after yield",
            &b_store.git.ident(),
            1_700_000_300,
        )
        .unwrap();
    req(
        &b_store,
        json!({"op": "advance", "commit": m, "shared": true}),
    );
    assert_eq!(
        listed_landings(&b_store, ch_b),
        [(l_b.clone(), json!(r_b))],
        "B had l_b live before the merge counted it in r_b's step"
    );

    fetch_ref(&a_repo, &b_repo, MAIN, "refs/remotes/b/main");
    fetch_ref(
        &a_repo,
        &b_repo,
        &format!("refs/aigit/v/{vb}"),
        "refs/remotes/b/vb",
    );
    req(
        &a_store,
        json!({"op": "publish", "change": ch_b, "commit": vb}),
    );
    req(
        &a_store,
        json!({"op": "advance", "commit": m, "shared": true}),
    );
    assert_eq!(listed_landings(&a_store, ch_b), []);
}

#[test]
fn q1_double_land_same_batch_revert_and_post_merge_human_revert() {
    let (a_repo, a_store, b_repo, b_store, base) = init_pair("core-q1");
    let ch = "cccccccccccccccccccccccccccccccc";
    let v1 = publish_ver(&a_store, &a_repo, ch, &base, "x.txt", "v1\n", "v1");
    let e_a = req(
        &a_store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    );
    assert_eq!(e_a["state"], "landed");
    let l_a = a_store.git.ref_commit(MAIN).unwrap().unwrap();

    // B also gets v1 and lands it independently as `l_b` (distinct landing commit).
    fetch_ref(
        &b_repo,
        &a_repo,
        &format!("refs/aigit/v/{v1}"),
        "refs/remotes/a/v1",
    );
    req(
        &b_store,
        json!({"op": "publish", "change": ch, "commit": v1}),
    );
    let e_b = req(
        &b_store,
        json!({"op": "enqueue", "change": ch, "version": v1, "message": "b lands v1"}),
    );
    assert_eq!(e_b["state"], "landed");
    let l_b = b_store.git.ref_commit(MAIN).unwrap().unwrap();
    assert_ne!(l_a, l_b);

    // B reverts its own `l_b` (`r_b`), then merges `l_a` (1st parent) + `r_b` (2nd parent).
    let rev_b = req(&b_store, json!({"op": "enqueue", "revert": l_b}));
    assert_eq!(rev_b["state"], "landed", "{rev_b}");
    let r_b = b_store.git.ref_commit(MAIN).unwrap().unwrap();

    fetch_ref(&a_repo, &b_repo, MAIN, "refs/remotes/b/main");
    let l_a_tree = a_store.git.tree_of(&l_a).unwrap();
    let m1 = a_store
        .git
        .commit_tree(
            &l_a_tree,
            &[&l_a, &r_b],
            "merge b after self-revert",
            &a_store.git.ident(),
            1_700_000_200,
        )
        .unwrap();

    // Both A and B advance(shared: true) to m1 -> v1 stays LIVE on both!
    req(
        &a_store,
        json!({"op": "advance", "commit": m1, "shared": true}),
    );
    fetch_ref(&b_repo, &a_repo, MAIN, "refs/remotes/a/main");
    req(
        &b_store,
        json!({"op": "advance", "commit": m1, "shared": true}),
    );

    for st in [&a_store, &b_store] {
        let view = req(
            st,
            json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
        );
        assert_eq!(view["changes"][0]["landing_count"], 1, "{view}");
        assert_eq!(view["changes"][0]["latest_landed"], true, "{view}");
    }

    // Post-merge human revert of `l_a` DOES revert v1 on both!
    let hr = req(&a_store, json!({"op": "enqueue", "revert": l_a}));
    assert_eq!(hr["state"], "landed", "{hr}");
    let after_hr = a_store.git.ref_commit(MAIN).unwrap().unwrap();
    fetch_ref(&b_repo, &a_repo, MAIN, "refs/remotes/a/main");
    req(
        &b_store,
        json!({"op": "advance", "commit": after_hr, "shared": true}),
    );

    for st in [&a_store, &b_store] {
        let view = req(
            st,
            json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
        );
        assert_eq!(view["changes"][0]["landing_count"], 0, "{view}");
        assert_eq!(view["changes"][0]["latest_landed"], false, "{view}");
    }
}

// A landing that reached this machine through the shared trunk but whose version never did
// (a pending landing) can be reverted here like any other; the machine that landed it sees
// the `Aigit-Revert` when the revert reaches it, counts the landing reverted and reopens.
#[test]
fn revert_a_pending_landing_from_another_machine() {
    let (a_repo, a_store, b_repo, b_store, base) = init_pair("core-pending-revert");
    let ch = "dddddddddddddddddddddddddddddddd";
    let v1 = publish_ver(&a_store, &a_repo, ch, &base, "x.txt", "from a\n", "a1");
    let e_a = req(
        &a_store,
        json!({"op": "enqueue", "change": ch, "version": v1}),
    );
    assert_eq!(e_a["state"], "landed", "{e_a}");
    let l_a = a_store.git.ref_commit(MAIN).unwrap().unwrap();

    // B takes A's trunk without A's version.
    fetch_ref(&b_repo, &a_repo, MAIN, "refs/remotes/a/main");
    req(
        &b_store,
        json!({"op": "advance", "commit": l_a, "shared": true}),
    );
    let rev = req(&b_store, json!({"op": "enqueue", "revert": l_a}));
    assert_eq!(rev["state"], "landed", "{rev}");
    let r_b = b_store.git.ref_commit(MAIN).unwrap().unwrap();
    assert!(
        !b_repo
            .git(&["ls-tree", "--name-only", &r_b])
            .contains("x.txt")
    );
    let again = req_err(&b_store, json!({"op": "enqueue", "revert": l_a}));
    assert_eq!(again.code, "reverted", "{again:?}");

    // A gets B's trunk: its own landing is reverted there and the change reopens.
    fetch_ref(&a_repo, &b_repo, MAIN, "refs/remotes/b/main");
    req(
        &a_store,
        json!({"op": "advance", "commit": r_b, "shared": true}),
    );
    let view = req(
        &a_store,
        json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
    );
    let item = &view["changes"][0];
    assert_eq!(item["latest_landed"], false, "{view}");
    assert_eq!(item["landings"][0]["reverted"], json!(r_b), "{view}");
    assert_eq!(item["state"], "open", "{view}");
    let events = req(&a_store, json!({"op": "events", "since": 0}));
    assert!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "reverted"
                && e["change"] == ch
                && e["data"]["main"] == json!(r_b)),
        "{events}"
    );

    // B receives the version later: the landing is known there, already reverted.
    fetch_ref(
        &b_repo,
        &a_repo,
        &format!("refs/aigit/v/{v1}"),
        "refs/remotes/a/v1",
    );
    req(
        &b_store,
        json!({"op": "publish", "change": ch, "commit": v1}),
    );
    let view = req(
        &b_store,
        json!({"op": "changes", "ids": [ch], "with": ["landings"]}),
    );
    assert_eq!(view["changes"][0]["latest_landed"], false, "{view}");
}
