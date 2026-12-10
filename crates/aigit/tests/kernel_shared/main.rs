//! Two-center integration tests for the three kernel multi-machine primitives
//! (`docs/plugins/multi-machine.md` “要补的三样”):
//! 1. `advance` with `shared: true`;
//! 2. Landings recognized from reachable trunk history (`liveVersion` / `computeLandings`)
//!    including landing-before-version promotion on `publish`;
//! 3. Main forward advance = any descendant (not restricted to first-parent line).
//!
//! All tests run real `aigit` processes across two independent `aigit init`
//! centers connected only via `git fetch` (no sync daemon).
#[path = "../common/mod.rs"]
mod common;

mod basics;
mod reverts_and_recovery;
mod review_bugs;

use common::{Lab, MAIN, Run};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;

/// Two independent centers sharing the same initial commit, connected only by `git fetch`.
pub struct Pair {
    pub a: Lab,
    pub b: Lab,
    pub base: String,
}

impl Pair {
    pub fn new(name: &str) -> Self {
        let a = Lab::new(&format!("{name}-a"));
        let base = a.main();
        let b = Lab::empty(&format!("{name}-b"));
        let b_repo = b.repo();
        fs::create_dir_all(&b_repo).unwrap();
        b.git(&b_repo, &["init", "-q", "-b", "main"]);
        b.git(
            &b_repo,
            &[
                "fetch",
                "-q",
                a.repo().to_str().unwrap(),
                "refs/heads/main:refs/remotes/a/main",
            ],
        );
        b.git(
            &b_repo,
            &["checkout", "-q", "-B", "main", "refs/remotes/a/main"],
        );
        b.quiet(&b_repo, &["init"]);
        b.quiet(&b_repo, &["queue", "run"]);
        assert_eq!(b.main(), base);
        Pair { a, b, base }
    }
}

/// Fetch `src`'s `refs/aigit/main` into `dst` under `refs/remotes/peer/main` and return its SHA.
pub fn fetch_main(dst: &Lab, src: &Lab) -> String {
    dst.git(
        &dst.repo(),
        &[
            "fetch",
            "-q",
            src.repo().to_str().unwrap(),
            &format!("{MAIN}:refs/remotes/peer/main"),
        ],
    );
    dst.git(&dst.repo(), &["rev-parse", "refs/remotes/peer/main"])
}

/// Fetch a published version commit (`refs/aigit/v/<change>/<ver>`) from `src` into `dst`.
pub fn fetch_version(dst: &Lab, src: &Lab, change: &str, ver: &str) {
    let refname = format!("refs/aigit/v/{change}/{ver}");
    dst.git(
        &dst.repo(),
        &[
            "fetch",
            "-q",
            src.repo().to_str().unwrap(),
            &format!("{refname}:refs/remotes/peer/v/{ver}"),
        ],
    );
}

/// Publish + land multiple independent line edits on `f.txt` that all share the
/// current `main` as their version base (so another center still at that base
/// can `publish` them before advancing `main`).
pub fn land_lines_from_current_base(
    lab: &Lab,
    specs: &[(&str, usize, &str)],
) -> Vec<(String, String, String)> {
    let wds: Vec<_> = specs.iter().map(|(name, _, _)| lab.connect(name)).collect();
    let mut published = Vec::with_capacity(specs.len());
    for (w, &(_, line, text)) in wds.iter().zip(specs.iter()) {
        lab.set_line(w, "f.txt", line, text);
        let pub_r = lab.quiet(w, &["publish"]);
        let ver = pub_r["published"].as_str().unwrap().to_string();
        let ch = lab.change(w);
        published.push((ch, ver));
    }
    let mut landed = Vec::with_capacity(published.len());
    for (ch, ver) in published {
        let enq = lab.request(json!({"op": "enqueue", "change": ch, "version": ver}));
        assert_eq!(enq.code, 0, "{} {}", enq.out, enq.err);
        assert_eq!(enq.json["state"], "landed", "{}", enq.out);
        let main_commit = lab.main();
        landed.push((ch, ver, main_commit));
    }
    landed
}

/// Publish + land one line edit on `f.txt` in a fresh workdir of `lab`.
/// Returns `(change_id, version_sha, landing_main_commit)`.
pub fn land_line(lab: &Lab, wd_name: &str, line: usize, text: &str) -> (String, String, String) {
    let w = lab.connect(wd_name);
    lab.set_line(&w, "f.txt", line, text);
    let pub_r = lab.quiet(&w, &["publish"]);
    let ver = pub_r["published"].as_str().unwrap().to_string();
    let ch = lab.change(&w);
    let enq = lab.request(json!({"op": "enqueue", "change": ch, "version": ver}));
    assert_eq!(enq.code, 0, "{} {}", enq.out, enq.err);
    assert_eq!(enq.json["state"], "landed", "{}", enq.out);
    let main_commit = lab.main();
    (ch, ver, main_commit)
}

/// Build a clean git merge commit inside `lab` with `parents = [p1, p2]` using `git merge-tree`.
pub fn make_merge_commit(lab: &Lab, p1: &str, p2: &str, msg: &str) -> String {
    let repo = lab.repo();
    let tree = lab.git(&repo, &["merge-tree", "--write-tree", p1, p2]);
    let tree = tree.lines().next().unwrap().trim().to_string();
    lab.git(
        &repo,
        &["commit-tree", &tree, "-p", p1, "-p", p2, "-m", msg],
    )
}

/// Call `advance` on `lab` with optional env overrides.
pub fn advance_env(lab: &Lab, body: Value, envs: &[(&str, &str)]) -> Run {
    let mut req = body;
    req["protocol"] = json!(2);
    req["op"] = json!("advance");
    let mut all_envs = vec![("AIGIT_NO_RUNNER", "1")];
    all_envs.extend_from_slice(envs);
    lab.run(&lab.repo(), &["request"], &all_envs, Some(&req.to_string()))
}

type TrunkLandingRow = (String, String, String, Option<String>, i64, Option<String>);

/// Normalized snapshot of SQLite landing/revert tables + `changes` view for rebuild parity checks.
#[derive(Debug, PartialEq, Eq)]
pub struct LandingSnapshot {
    pub landings: Vec<(String, String, String)>,
    pub reverted: Vec<(String, String)>,
    pub trunk_landings: Vec<TrunkLandingRow>,
    pub changes: BTreeMap<String, Value>,
}

pub fn capture_landing_snapshot(lab: &Lab) -> LandingSnapshot {
    let db = Connection::open(lab.data().join("state.db")).unwrap();
    let landings = db
        .prepare("SELECT main_commit, change_id, version FROM landings ORDER BY change_id, rowid")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let reverted = db
        .prepare("SELECT landing, main_commit FROM reverted ORDER BY landing, main_commit")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let trunk_landings = db
        .prepare(
            "SELECT main_commit, change_id, version, reverted_by, spell_live, spell_reverted_by
             FROM trunk_landings ORDER BY step_no, batch_ord, main_commit",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let resp = lab.request(json!({"op": "changes", "all": true, "with": ["landings"]}));
    assert_eq!(resp.code, 0, "{}", resp.out);
    let mut changes = BTreeMap::new();
    for item in resp.json["changes"].as_array().unwrap() {
        let id = item["id"].as_str().unwrap().to_string();
        let slim = json!({
            "state": item["state"],
            "latest_landed": item["latest_landed"],
            "landing_count": item["landing_count"],
            "last_landing": item["last_landing"],
            "landings": item["landings"],
        });
        changes.insert(id, slim);
    }
    LandingSnapshot {
        landings,
        reverted,
        trunk_landings,
        changes,
    }
}

/// Clear all SQLite landing/revert tables and `meta.last_main`, then trigger
/// reconcile via a normal request and assert row-for-row identical tables & views.
pub fn assert_rebuild_matches(lab: &Lab, label: &str) {
    let before = capture_landing_snapshot(lab);
    {
        let db = Connection::open(lab.data().join("state.db")).unwrap();
        db.execute_batch(
            "DELETE FROM landings;
             DELETE FROM reverted;
             DELETE FROM trunk_landings;
             DELETE FROM meta WHERE key='last_main';",
        )
        .unwrap();
    }
    let ping = lab.request(json!({"op": "main"}));
    assert_eq!(ping.code, 0, "{label}: {}", ping.out);
    let after = capture_landing_snapshot(lab);
    assert_eq!(
        before, after,
        "{label}: rebuilt landing tables/views diverged from incremental history"
    );
}
