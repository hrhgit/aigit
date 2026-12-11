//! Kernel `op:"merge"` with `change` and `theirs`: the change's landings and
//! reverts count as of `theirs`, so following trunk one step at a time across
//! the change's own landings merges cleanly (docs/core/merge.md).
mod common;
use common::Lab;
use serde_json::{Value, json};
use std::path::Path;

/// Publish the directory and land that version; returns `(change, new main)`.
fn land(lab: &Lab, w: &Path, runner: &Path) -> (String, String) {
    let published = lab.quiet(w, &["publish"]);
    let change = published["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let queued =
        lab.request(json!({"op":"enqueue","change":change,"version":published["published"]}));
    assert_eq!(queued.code, 0, "{}", queued.out);
    lab.quiet(runner, &["queue", "run"]);
    (change, lab.main())
}

fn tree_of(lab: &Lab, w: &Path) -> String {
    lab.quiet(w, &["publish"])["status"]["version"]["tree"]
        .as_str()
        .unwrap()
        .to_string()
}

fn merge(lab: &Lab, change: &str, base: &str, tree: &str, theirs: &str) -> Value {
    let r =
        lab.request(json!({"op":"merge","change":change,"base":base,"tree":tree,"theirs":theirs}));
    assert_eq!(r.code, 0, "{}", r.out);
    r.json
}

fn line_2(lab: &Lab, tree: &Value) -> String {
    let content = lab.git(
        &lab.repo(),
        &["show", &format!("{}:f.txt", tree.as_str().unwrap())],
    );
    content.lines().nth(1).unwrap().to_string()
}

#[test]
fn stepping_across_two_own_landings_of_one_line_is_clean() {
    let lab = Lab::new("merge-at-theirs-two");
    let w = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.no_follow();
    let m0 = lab.main();
    lab.set_line(&w, "f.txt", 2, "v1");
    let (change, l1) = land(&lab, &w, &peer);
    lab.set_line(&w, "f.txt", 2, "v2");
    let (_, l2) = land(&lab, &w, &peer);
    lab.set_line(&w, "f.txt", 2, "v3");
    let t3 = tree_of(&lab, &w);

    let step1 = merge(&lab, &change, &m0, &t3, &l1);
    assert_eq!(step1["conflicts"], json!([]), "{step1}");
    assert_eq!(line_2(&lab, &step1["tree"]), "v3");
    let step2 = merge(&lab, &change, &l1, step1["tree"].as_str().unwrap(), &l2);
    assert_eq!(step2["conflicts"], json!([]), "{step2}");
    assert_eq!(line_2(&lab, &step2["tree"]), "v3");
    // One step straight to the newest landing is unchanged.
    let direct = merge(&lab, &change, &m0, &t3, &l2);
    assert_eq!(direct["conflicts"], json!([]), "{direct}");
    assert_eq!(direct["tree"], step2["tree"]);
}

#[test]
fn stepping_onto_an_own_landing_reverted_later_is_clean() {
    let lab = Lab::new("merge-at-theirs-reverted");
    let w = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.no_follow();
    let m0 = lab.main();
    lab.set_line(&w, "f.txt", 2, "v1");
    let (change, l1) = land(&lab, &w, &peer);
    lab.quiet(&peer, &["revert", &l1]);
    let r1 = lab.main();
    assert_ne!(r1, l1);
    lab.set_line(&w, "f.txt", 2, "v2");
    let t2 = tree_of(&lab, &w);

    // At `theirs = L1` the revert has not happened yet: L1 is the change's own landing.
    let step1 = merge(&lab, &change, &m0, &t2, &l1);
    assert_eq!(step1["conflicts"], json!([]), "{step1}");
    assert_eq!(line_2(&lab, &step1["tree"]), "v2");
    // Without `theirs` (current main) a reverted landing does not count, as before.
    let now = lab.request(json!({"op":"merge","change":change,"base":m0,"tree":t2}));
    assert_eq!(now.code, 0, "{}", now.out);
    assert_eq!(
        now.json["base_tree"],
        lab.git(&lab.repo(), &["rev-parse", &format!("{m0}^{{tree}}")])
    );
}
