//! Randomized differential test between two independent centers exchanging
//! commits via real `git fetch`, manual merges (including swapped parents),
//! reverts, rollbacks, and late out-of-order `publish`.
//!
//! Checks:
//! 1. Incremental tables & `op: "changes"` view == cleared & rebuilt tables/view;
//! 2. Converged Center A == Converged Center B == Fresh (version-first) == Fresh (landing-first);
//! 3. Folded incremental `landed`/`reverted` event stream is well-formed (no
//!    duplicate `landed`, no unmatched `reverted`, `reverted.landing` matches
//!    prior `landed.main`) AND matches the one-shot fresh center's `landed` events.
mod common;

use aigit_core::git::MAIN;
use aigit_core::request;
use aigit_core::store::Store;
use common::{Repo, expensive};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }
}

fn req(store: &Store, mut body: Value) -> Value {
    body["protocol"] = json!(2);
    request::handle(store, &body).unwrap_or_else(|e| panic!("request {body} failed: {e:?}"))
}

fn try_req(store: &Store, mut body: Value) -> aigit_core::Result<Value> {
    body["protocol"] = json!(2);
    request::handle(store, &body)
}

struct Center {
    repo: Repo,
    store: Store,
    published: BTreeSet<(String, String)>,
    pub_order: Vec<(String, String)>,
}

impl Center {
    fn main(&self) -> String {
        self.store.git.ref_commit(MAIN).unwrap().unwrap()
    }

    fn fetch_from(&self, peer: &Center, src_ref: &str, dst_ref: &str) -> String {
        self.repo.git(&[
            "fetch",
            "-q",
            peer.repo.dir().to_str().unwrap(),
            &format!("{src_ref}:{dst_ref}"),
        ]);
        self.repo.git(&["rev-parse", dst_ref])
    }

    fn publish_if_needed(&mut self, change: &str, ver: &str) {
        if self.published.insert((change.to_string(), ver.to_string())) {
            let r = req(
                &self.store,
                json!({"op": "publish", "change": change, "commit": ver}),
            );
            assert_eq!(r["added"], true, "{r}");
            self.pub_order.push((change.to_string(), ver.to_string()));
        }
    }
}

type TrunkSnapRow = (String, String, String, Option<String>, Option<String>);

#[derive(Debug, PartialEq, Eq)]
struct Snap {
    trunk: Vec<TrunkSnapRow>,
    landings: Vec<(String, String, String)>,
    reverted: Vec<(String, String)>,
    changes: BTreeMap<String, Value>,
}

fn snapshot(center: &Center) -> Snap {
    let db = Connection::open(center.store.dir.join("state.db")).unwrap();
    let trunk = db
        .prepare(
            "SELECT main_commit, change_id, version, reverted_by, reverted_intent
             FROM trunk_landings ORDER BY step_no, batch_ord, main_commit",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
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
    let view = req(
        &center.store,
        json!({"op": "changes", "all": true, "with": ["landings"]}),
    );
    let mut changes = BTreeMap::new();
    for item in view["changes"].as_array().unwrap() {
        let id = item["id"].as_str().unwrap().to_string();
        changes.insert(
            id,
            json!({
                "latest_landed": item["latest_landed"],
                "landing_count": item["landing_count"],
                "last_landing": item["last_landing"],
                "landings": item["landings"],
            }),
        );
    }
    Snap {
        trunk,
        landings,
        reverted,
        changes,
    }
}

fn assert_watermark_rebuild_eq(center: &Center, ctx: &str) {
    let before = snapshot(center);
    let ev_before = req(&center.store, json!({"op": "events", "since": 0}))["events"]
        .as_array()
        .unwrap()
        .len();
    {
        let db = Connection::open(center.store.dir.join("state.db")).unwrap();
        db.execute_batch(
            "DELETE FROM meta WHERE key IN ('last_main', 'trunk_main', 'trunk_step', 'trunk_guard');",
        )
        .unwrap();
    }
    center.store.done();
    req(&center.store, json!({"op": "main"}));
    let after = snapshot(center);
    let ev_after = req(&center.store, json!({"op": "events", "since": 0}))["events"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(before, after, "{ctx}: watermark rebuild diverged");
    assert_eq!(
        ev_before, ev_after,
        "{ctx}: watermark-only full rebuild with intact trunk_landings must emit 0 events"
    );
}

fn assert_wipe_rebuild_eq(center: &Center, ctx: &str) {
    let before = snapshot(center);
    {
        let db = Connection::open(center.store.dir.join("state.db")).unwrap();
        db.execute_batch(
            "DELETE FROM landings;
             DELETE FROM reverted;
             DELETE FROM trunk_landings;
             DELETE FROM meta WHERE key IN ('last_main', 'trunk_main', 'trunk_step', 'trunk_guard');",
        )
        .unwrap();
    }
    center.store.done();
    req(&center.store, json!({"op": "main"}));
    let after = snapshot(center);
    assert_eq!(before, after, "{ctx}: full wipe rebuild diverged");
}

fn fold_events(center: &Center, ctx: &str) -> BTreeMap<String, (String, String)> {
    let evs = req(&center.store, json!({"op": "events", "since": 0}))["events"]
        .as_array()
        .unwrap()
        .clone();
    let mut live: BTreeMap<String, (String, String)> = BTreeMap::new();
    for ev in &evs {
        let kind = ev["kind"].as_str().unwrap();
        if kind == "landed" {
            let ch = ev["change"].as_str().unwrap().to_string();
            let ver = ev["data"]["version"].as_str().unwrap().to_string();
            let mc = ev["data"]["main"].as_str().unwrap().to_string();
            let prev = live.insert(mc.clone(), (ch.clone(), ver.clone()));
            assert!(
                prev.is_none(),
                "{ctx}: double landed for commit {mc} ({ch},{ver}): {ev}"
            );
        } else if kind == "reverted" {
            let ch = ev["change"].as_str().unwrap().to_string();
            let ver = ev["data"]["version"].as_str().unwrap().to_string();
            let landing = ev["data"]["landing"].as_str().unwrap().to_string();
            let prev = live.remove(&landing);
            assert_eq!(
                prev,
                Some((ch.clone(), ver.clone())),
                "{ctx}: reverted.landing mismatch for {landing} ({ch},{ver}): {ev}"
            );
        }
    }
    live
}

fn clone_fresh_center(name: &str, origin: &Repo) -> Center {
    let repo = Repo::new(name);
    repo.git(&[
        "fetch",
        "-q",
        origin.dir().to_str().unwrap(),
        "refs/heads/main:refs/remotes/a/main",
    ]);
    repo.git(&["checkout", "-q", "-B", "main", "refs/remotes/a/main"]);
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    Center {
        repo,
        store,
        published: BTreeSet::new(),
        pub_order: Vec::new(),
    }
}

fn make_pair(seed: u64) -> (Center, Center, String) {
    let a_repo = Repo::new(&format!("rdiff-{seed}-a"));
    fs::write(a_repo.dir().join("base.txt"), "0\n").unwrap();
    a_repo.git(&["add", "base.txt"]);
    a_repo.git(&["commit", "-q", "-m", "init"]);
    let base = a_repo.git(&["rev-parse", "HEAD"]);
    let a_store = Store::init(&a_repo.dir().join(".git"), &a_repo.dir(), Some("main")).unwrap();
    let b = clone_fresh_center(&format!("rdiff-{seed}-b"), &a_repo);
    (
        Center {
            repo: a_repo,
            store: a_store,
            published: BTreeSet::new(),
            pub_order: Vec::new(),
        },
        b,
        base,
    )
}

struct SimCtx {
    seed: u64,
    base: String,
    changes: Vec<String>,
    all_versions: Vec<(String, String, usize)>,
    landing_commits: Vec<String>,
    ts: i64,
}

fn step_publish_and_land(rng: &mut Rng, c: &mut Center, ctx: &mut SimCtx, who: usize, step: usize) {
    let ch = ctx.changes[rng.pick(ctx.changes.len())].clone();
    let fname = format!("f_{}_{step}.txt", ctx.seed);
    c.repo.git(&["checkout", "-q", "--detach", &ctx.base]);
    fs::write(c.repo.dir().join(&fname), format!("{}-{step}\n", ctx.seed)).unwrap();
    c.repo.git(&["add", &fname]);
    let tree = c.repo.git(&["write-tree"]);
    let ver = c
        .store
        .git
        .commit_tree(
            &tree,
            &[&ctx.base],
            &format!("v {step}\n\nAigit-Change: {ch}\n"),
            &c.store.git.ident(),
            ctx.ts,
        )
        .unwrap();
    c.repo
        .git(&["update-ref", &format!("refs/aigit/v/{ch}/{ver}"), &ver]);
    if try_req(
        &c.store,
        json!({"op": "publish", "change": ch, "commit": ver}),
    )
    .is_ok()
        && c.published.insert((ch.clone(), ver.clone()))
    {
        c.pub_order.push((ch.clone(), ver.clone()));
    }
    if let Ok(r) = try_req(
        &c.store,
        json!({"op": "enqueue", "change": ch, "version": ver}),
    ) && r["state"] == "landed"
    {
        ctx.landing_commits.push(c.main());
        if rng.pick(2) == 0 {
            let _ = try_req(
                &c.store,
                json!({"op": "close", "change": ch, "reason": "landed"}),
            );
        }
    }
    ctx.all_versions.push((ch, ver, who));
}

fn run_one_step(rng: &mut Rng, a: &mut Center, b: &mut Center, ctx: &mut SimCtx, step: usize) {
    ctx.ts += 1;
    let who = rng.pick(2);
    match rng.pick(6) {
        0 | 1 => {
            let c = if who == 0 { a } else { b };
            step_publish_and_land(rng, c, ctx, who, step);
        }
        2 => {
            if !ctx.landing_commits.is_empty() {
                let c = if who == 0 { a } else { b };
                let target = &ctx.landing_commits[rng.pick(ctx.landing_commits.len())];
                let mut body = json!({"op": "enqueue", "revert": target});
                if rng.pick(3) == 0 {
                    body["intent"] = json!("retry");
                }
                let _ = try_req(&c.store, body);
            }
        }
        3 => {
            let c = if who == 0 { a } else { b };
            let cur = c.main();
            let mut body = json!({"op": "enqueue", "to": ctx.base, "expect": {"main": cur}});
            if rng.pick(3) == 0 {
                body["intent"] = json!("retry");
            }
            let _ = try_req(&c.store, body);
        }
        4 => {
            let swap = rng.pick(2) == 0;
            let (dst, src) = if who == 0 { (&*a, &*b) } else { (&*b, &*a) };
            let peer_tip = dst.fetch_from(src, MAIN, &format!("refs/remotes/peer/m{step}"));
            let local_tip = dst.main();
            if peer_tip != local_tip && !dst.store.git.is_ancestor(&peer_tip, &local_tip).unwrap() {
                let target = if dst.store.git.is_ancestor(&local_tip, &peer_tip).unwrap() {
                    peer_tip
                } else {
                    let tree = dst.store.git.tree_of(&local_tip).unwrap();
                    let parents = if swap {
                        [peer_tip.as_str(), local_tip.as_str()]
                    } else {
                        [local_tip.as_str(), peer_tip.as_str()]
                    };
                    dst.store
                        .git
                        .commit_tree(
                            &tree,
                            &parents,
                            &format!("merge {step}"),
                            &dst.store.git.ident(),
                            ctx.ts,
                        )
                        .unwrap()
                };
                let _ = try_req(
                    &dst.store,
                    json!({"op": "advance", "commit": target, "shared": true}),
                );
            }
        }
        _ => {
            if !ctx.all_versions.is_empty() {
                let (ch, ver, owner) = ctx.all_versions[rng.pick(ctx.all_versions.len())].clone();
                let (dst, src) = if owner == 0 { (b, &*a) } else { (a, &*b) };
                if !dst.published.contains(&(ch.clone(), ver.clone())) {
                    let rname = format!("refs/aigit/v/{ch}/{ver}");
                    dst.fetch_from(src, &rname, &rname);
                    if try_req(
                        &dst.store,
                        json!({"op": "publish", "change": ch, "commit": ver}),
                    )
                    .is_ok()
                        && dst.published.insert((ch.clone(), ver.clone()))
                    {
                        dst.pub_order.push((ch, ver));
                    }
                }
            }
        }
    }
}

fn assert_fresh_centers_parity(
    a: &Center,
    final_tip: &str,
    a_live: &BTreeMap<String, (String, String)>,
    seed: u64,
) {
    // Fresh center 1 (version-first, one-shot advance): publish A's known versions in same seq order.
    let mut fresh = clone_fresh_center(&format!("rdiff-{seed}-fresh"), &a.repo);
    for (ch, ver) in &a.pub_order {
        let rname = format!("refs/aigit/v/{ch}/{ver}");
        fresh.fetch_from(a, &rname, &rname);
        fresh.publish_if_needed(ch, ver);
    }
    fresh.fetch_from(a, MAIN, "refs/remotes/peer/final");
    req(
        &fresh.store,
        json!({"op": "advance", "commit": final_tip, "shared": true}),
    );
    assert_eq!(snapshot(a), snapshot(&fresh), "seed={seed}: A != fresh");
    let fresh_live = fold_events(&fresh, &format!("seed={seed} fresh"));
    assert_eq!(
        a_live, &fresh_live,
        "seed={seed}: A folded events != fresh one-shot"
    );
    let fresh_revs = req(&fresh.store, json!({"op": "events", "since": 0}))["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "reverted")
        .count();
    assert_eq!(
        fresh_revs, 0,
        "seed={seed}: fresh one-shot must emit 0 reverted events"
    );

    // Fresh center 2 (landing-first, reversed out-of-order publish).
    let mut late = clone_fresh_center(&format!("rdiff-{seed}-late"), &a.repo);
    late.fetch_from(a, MAIN, "refs/remotes/peer/final");
    req(
        &late.store,
        json!({"op": "advance", "commit": final_tip, "shared": true}),
    );
    for (ch, ver) in a.pub_order.iter().rev() {
        let rname = format!("refs/aigit/v/{ch}/{ver}");
        late.fetch_from(a, &rname, &rname);
        late.publish_if_needed(ch, ver);
    }
    let (sa, sl) = (snapshot(a), snapshot(&late));
    assert_eq!(sa.trunk, sl.trunk, "seed={seed}: trunk != late");
    assert_eq!(
        sa.landings, sl.landings,
        "seed={seed}: landings order != late"
    );
    assert_eq!(sa.reverted, sl.reverted, "seed={seed}: reverted != late");
    for (ch, ca) in &sa.changes {
        let cl = &sl.changes[ch];
        assert_eq!(ca["landing_count"], cl["landing_count"], "seed={seed} {ch}");
        assert_eq!(ca["last_landing"], cl["last_landing"], "seed={seed} {ch}");
        assert_eq!(ca["landings"], cl["landings"], "seed={seed} {ch}");
    }
    assert_eq!(a_live, &fold_events(&late, &format!("seed={seed} late")));

    // Fresh center 3 (R-02): initialized directly on `final_tip` BEFORE publishing versions.
    let pre_repo = Repo::new(&format!("rdiff-{seed}-preinit"));
    pre_repo.git(&[
        "fetch",
        "-q",
        a.repo.dir().to_str().unwrap(),
        &format!("{MAIN}:refs/remotes/a/main"),
    ]);
    pre_repo.git(&["checkout", "-q", "-B", "main", "refs/remotes/a/main"]);
    let pre_store =
        Store::init(&pre_repo.dir().join(".git"), &pre_repo.dir(), Some("main")).unwrap();
    let mut pre = Center {
        repo: pre_repo,
        store: pre_store,
        published: BTreeSet::new(),
        pub_order: Vec::new(),
    };
    assert_eq!(
        req(&pre.store, json!({"op": "events", "since": 0}))["events"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "seed={seed}: fresh init on preexisting history must emit 0 events"
    );
    for (ch, ver) in &a.pub_order {
        let rname = format!("refs/aigit/v/{ch}/{ver}");
        pre.fetch_from(a, &rname, &rname);
        pre.publish_if_needed(ch, ver);
    }
    assert_eq!(snapshot(a), snapshot(&pre), "seed={seed}: A != preinit");
    assert_eq!(a_live, &fold_events(&pre, &format!("seed={seed} preinit")));
}

fn converge_and_verify(a: &mut Center, b: &mut Center, ctx: &SimCtx) {
    let seed = ctx.seed;
    for (ch, ver, owner) in &ctx.all_versions {
        let (dst, src) = if *owner == 0 {
            (&mut *b, &*a)
        } else {
            (&mut *a, &*b)
        };
        let rname = format!("refs/aigit/v/{ch}/{ver}");
        if !dst.published.contains(&(ch.clone(), ver.clone())) {
            dst.fetch_from(src, &rname, &rname);
            if try_req(
                &dst.store,
                json!({"op": "publish", "change": ch, "commit": ver}),
            )
            .is_ok()
                && dst.published.insert((ch.clone(), ver.clone()))
            {
                dst.pub_order.push((ch.clone(), ver.clone()));
            }
        }
    }
    let b_tip = a.fetch_from(b, MAIN, "refs/remotes/peer/final");
    let a_tip = a.main();
    let final_tip = if a_tip == b_tip || a.store.git.is_ancestor(&b_tip, &a_tip).unwrap() {
        a_tip
    } else if a.store.git.is_ancestor(&a_tip, &b_tip).unwrap() {
        b_tip
    } else {
        let tree = a.store.git.tree_of(&a_tip).unwrap();
        a.store
            .git
            .commit_tree(
                &tree,
                &[&b_tip, &a_tip],
                "final merge",
                &a.store.git.ident(),
                ctx.ts + 10,
            )
            .unwrap()
    };
    req(
        &a.store,
        json!({"op": "advance", "commit": final_tip, "shared": true}),
    );
    assert_eq!(b.fetch_from(a, MAIN, "refs/remotes/peer/final"), final_tip);
    req(
        &b.store,
        json!({"op": "advance", "commit": final_tip, "shared": true}),
    );

    let a_live = fold_events(a, &format!("seed={seed} A"));
    let b_live = fold_events(b, &format!("seed={seed} B"));
    let shared_known: BTreeSet<(String, String)> =
        a.published.intersection(&b.published).cloned().collect();
    let filter_live =
        |m: &BTreeMap<String, (String, String)>| -> BTreeMap<String, (String, String)> {
            m.iter()
                .filter(|(_, cv)| shared_known.contains(*cv))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
    assert_eq!(
        filter_live(&a_live),
        filter_live(&b_live),
        "seed={seed}: A vs B folded events"
    );
    assert_fresh_centers_parity(a, &final_tip, &a_live, seed);
    assert_wipe_rebuild_eq(a, &format!("seed={seed} final A"));
    assert_wipe_rebuild_eq(b, &format!("seed={seed} final B"));
}

fn run_seed(seed: u64, steps: usize) {
    let mut rng = Rng(seed ^ 0x9e37_79b9_7f4a_7c15);
    let (mut a, mut b, base) = make_pair(seed);
    let mut ctx = SimCtx {
        seed,
        base,
        changes: (1..=4).map(|i| format!("{i:032x}")).collect(),
        all_versions: Vec::new(),
        landing_commits: Vec::new(),
        ts: 1_700_000_010,
    };
    for step in 0..steps {
        run_one_step(&mut rng, &mut a, &mut b, &mut ctx, step);
        if step % 6 == 5 {
            assert_watermark_rebuild_eq(&a, &format!("seed={seed} step={step} A"));
            assert_watermark_rebuild_eq(&b, &format!("seed={seed} step={step} B"));
        }
    }
    converge_and_verify(&mut a, &mut b, &ctx);
}

#[test]
fn random_two_center_histories_match_rebuild_and_fresh_center() {
    let (seeds, steps) = if expensive() { (40, 22) } else { (10, 14) };
    for seed in 1..=seeds {
        run_seed(seed, steps);
    }
}
