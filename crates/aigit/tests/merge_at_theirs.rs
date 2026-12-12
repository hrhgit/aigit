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

#[test]
fn stepping_onto_a_relanding_after_a_revert_is_clean() {
    // L1, revert R1, then L2 from the same base: base L1 still holds L1, so
    // L2's own changes are relative to L1 (review X12).
    let lab = Lab::new("merge-at-theirs-reland");
    let w = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.no_follow();
    let m0 = lab.main();
    lab.set_line(&w, "f.txt", 2, "v1");
    let (change, l1) = land(&lab, &w, &peer);
    lab.quiet(&peer, &["revert", &l1]);
    lab.set_line(&w, "f.txt", 2, "v2");
    let (_, l2) = land(&lab, &w, &peer);
    lab.set_line(&w, "f.txt", 2, "v3");
    let t3 = tree_of(&lab, &w);

    let step1 = merge(&lab, &change, &m0, &t3, &l1);
    assert_eq!(step1["conflicts"], json!([]), "{step1}");
    let step2 = merge(&lab, &change, &l1, step1["tree"].as_str().unwrap(), &l2);
    assert_eq!(step2["conflicts"], json!([]), "{step2}");
    assert_eq!(line_2(&lab, &step2["tree"]), "v3");
}

#[test]
fn short_ids_and_trees_are_resolved() {
    let lab = Lab::new("merge-at-theirs-ids");
    let w = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.no_follow();
    let m0 = lab.main();
    lab.set_line(&w, "f.txt", 2, "v1");
    let (change, l1) = land(&lab, &w, &peer);
    lab.set_line(&w, "f.txt", 2, "v2");
    land(&lab, &w, &peer);
    lab.set_line(&w, "f.txt", 2, "v3");
    let t3 = tree_of(&lab, &w);

    // A short `theirs` counts as of that commit, like the full id (review X14).
    let full = merge(&lab, &change, &m0, &t3, &l1);
    let short = merge(&lab, &change, &m0[..10], &t3, &l1[..10]);
    assert_eq!(short["conflicts"], json!([]), "{short}");
    assert_eq!(short["base_tree"], full["base_tree"]);
    // With `change`, `base` must be a commit (review X15).
    let m0_tree = lab.git(&lab.repo(), &["rev-parse", &format!("{m0}^{{tree}}")]);
    let r = lab.request(json!({"op":"merge","change":change,"base":m0_tree,"tree":t3}));
    assert_ne!(r.code, 0, "{}", r.out);
    assert!(r.out.contains("usage"), "{}", r.out);
    // `tree` given as a commit answers with a tree.
    let trivial = lab.request(json!({"op":"merge","base":m0,"tree":l1,"theirs":m0}));
    assert_eq!(trivial.code, 0, "{}", trivial.out);
    let id = trivial.json["tree"].as_str().unwrap();
    assert_eq!(lab.git(&lab.repo(), &["cat-file", "-t", id]), "tree");
}

#[test]
fn following_an_own_landing_after_starting_a_new_change_is_clean() {
    // The step onto L1 counts L1's own change, not the directory's current
    // one (review X13).
    let lab = Lab::new("merge-at-theirs-new-change");
    let w = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.no_follow();
    lab.set_line(&w, "f.txt", 2, "v1");
    let (_, l1) = land(&lab, &w, &peer);
    lab.quiet(&w, &["new", "next work"]);
    lab.set_line(&w, "f.txt", 2, "v2");
    let synced = lab.quiet(&w, &["sync"]);
    assert_eq!(synced["pending"], json!([]), "{synced}");
    assert_eq!(lab.git(&w, &["rev-parse", "HEAD"]), l1);
    let content = std::fs::read_to_string(w.join("f.txt")).unwrap();
    assert_eq!(content.lines().nth(1), Some("v2"));
}

#[test]
fn following_two_landed_local_commits_keeps_uncommitted_edits_out_of_head() {
    // H1 landed as L1, H2 as L2, then H3 and an uncommitted edit of the same
    // line: H2 is measured from H1, so the catch-up commit takes no
    // uncommitted content (review X11).
    let lab = Lab::new("merge-at-theirs-local-commits");
    let w = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.no_follow();
    for v in ["v1", "v2"] {
        lab.set_line(&w, "f.txt", 2, v);
        lab.git(&w, &["commit", "-qam", v]);
        land(&lab, &w, &peer);
    }
    lab.set_line(&w, "f.txt", 2, "v3");
    lab.git(&w, &["commit", "-qam", "v3"]);
    lab.set_line(&w, "f.txt", 2, "uncommitted");
    let synced = lab.quiet(&w, &["sync"]);
    assert_eq!(synced["pending"], json!([]), "{synced}");
    let head_f = lab.git(&w, &["show", "HEAD:f.txt"]);
    assert_eq!(head_f.lines().nth(1), Some("v3"), "{head_f}");
    let disk = std::fs::read_to_string(w.join("f.txt")).unwrap();
    assert_eq!(disk.lines().nth(1), Some("uncommitted"));
}

/// `version`: the tree holds the change only up to that version, so a later
/// version's landing (say a collaborator's) does not move the base and is not
/// read as being taken back (X10).
#[test]
fn version_bounds_which_landings_move_the_base() {
    let lab = Lab::new("merge-version-bound");
    let w = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.no_follow();
    let m0 = lab.main();
    lab.set_line(&w, "f.txt", 2, "v1");
    let p1 = lab.quiet(&w, &["publish"]);
    let change = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = p1["published"].as_str().unwrap().to_string();
    let t1 = p1["status"]["version"]["tree"]
        .as_str()
        .unwrap()
        .to_string();
    lab.request(json!({"op":"enqueue","change":change,"version":v1}));
    lab.quiet(&peer, &["queue", "run"]);
    lab.set_line(&w, "f.txt", 3, "v2");
    let (_, l2) = land(&lab, &w, &peer);

    let line_3 = |tree: &Value| {
        let content = lab.git(
            &lab.repo(),
            &["show", &format!("{}:f.txt", tree.as_str().unwrap())],
        );
        content.lines().nth(2).unwrap().to_string()
    };
    let bounded = lab.request(json!({"op":"merge","change":change,"version":&v1[..12],
        "base":m0,"tree":t1,"theirs":l2}));
    assert_eq!(bounded.code, 0, "{}", bounded.out);
    assert_eq!(bounded.json["conflicts"], json!([]));
    assert_eq!(line_3(&bounded.json["tree"]), "v2", "{}", bounded.out);
    // Without `version` the later landing moves the base and v2 reads as taken back.
    let unbounded = merge(&lab, &change, &m0, &t1, &l2);
    assert_eq!(line_3(&unbounded["tree"]), "3", "{unbounded}");

    let stray = lab.request(json!({"op":"merge","version":v1,"base":m0,"tree":t1}));
    assert_eq!(stray.json["error"], "usage", "{}", stray.out);
    let other = lab.request(json!({"op":"merge","change":change,"version":m0,"base":m0,"tree":t1}));
    assert_eq!(other.json["error"], "not_found", "{}", other.out);
}
