//! Recovering when `aigit-work.json` is lost (W03 #2/#3):
//! matches current file tree against all versions of the change first, and
//! falls back to the first version so later collaborator versions are 3-way
//! merged by `adopt` without overwriting them (`docs/core/merge.md`).
mod common;

use common::Lab;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

fn work_json(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"])).join("aigit-work.json")
}

/// Publish collaborator `v2` directly onto `change` on top of `v1`.
fn publish_collaborator_v2(lab: &Lab, helper: &Path, change: &str, v1: &str, base: &str) -> String {
    let repo = lab.repo();
    lab.git(helper, &["add", "-A"]);
    let tree = lab.git(helper, &["write-tree"]);
    let msg = format!("collab v2\n\nAigit-Change: {change}\nAigit-Previous: {v1}\n");
    let v2 = lab.git(&repo, &["commit-tree", &tree, "-p", base, "-m", &msg]);
    let r = lab.request(json!({
        "op": "publish", "change": change, "commit": v2, "expect": {"latest": v1},
    }));
    assert_eq!(r.code, 0, "{}", r.out);
    v2
}

/// W03 #2 (exact v1 files): collaborator publishes v2 on v1, original dir loses
/// `aigit-work.json`, next `sync` recognizes files match v1 and adopts v2 cleanly.
#[test]
fn lost_state_sync_preserves_collaborator_v2_when_files_match_v1() {
    let lab = Lab::new("lost-state-match-v1");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    lab.set_line(&w1, "f.txt", 2, "w1-line2");
    let pub1 = lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    let v1 = pub1["published"].as_str().unwrap().to_string();
    let base = pub1["base"].as_str().unwrap().to_string();

    lab.set_line(&w2, "f.txt", 2, "w1-line2");
    lab.set_line(&w2, "f.txt", 5, "w2-line5");
    let v2 = publish_collaborator_v2(&lab, &w2, &c1, &v1, &base);

    fs::remove_file(work_json(&lab, &w1)).unwrap();
    let synced = lab.ok(&w1, &["sync"]);
    assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");
    let text = lab.read(&w1, "f.txt");
    assert!(text.contains("w1-line2"), "{text}");
    assert!(
        text.contains("w2-line5"),
        "v2 must be adopted, not clobbered: {text}"
    );
    assert_eq!(
        synced["status"]["version"]["commit"],
        v2.as_str(),
        "{synced}"
    );
}

/// W03 #2 (local edits on top of v1): collaborator publishes v2 on v1, original
/// dir edits another line and loses `aigit-work.json`:
/// - plain `publish` rejects with `stale` (refusing to clobber v2);
/// - `sync` falls back to v1 and 3-way merges v2 cleanly with local edits.
#[test]
fn lost_state_sync_preserves_collaborator_v2_with_local_edits() {
    let lab = Lab::new("lost-state-merge-v2");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    lab.set_line(&w1, "f.txt", 2, "w1-line2");
    let pub1 = lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    let v1 = pub1["published"].as_str().unwrap().to_string();
    let base = pub1["base"].as_str().unwrap().to_string();

    lab.set_line(&w2, "f.txt", 2, "w1-line2");
    lab.set_line(&w2, "f.txt", 5, "w2-line5");
    publish_collaborator_v2(&lab, &w2, &c1, &v1, &base);

    lab.set_line(&w1, "f.txt", 3, "w1-line3");
    fs::remove_file(work_json(&lab, &w1)).unwrap();

    // Plain `publish` refuses to clobber collaborator's v2.
    let stale = lab.run(&w1, &["publish"], &[], None);
    assert_eq!(stale.code, 1, "{}", stale.out);
    assert_eq!(stale.json["error"], "changed", "{}", stale.out);

    // `sync` adopts v2 via 3-way merge against v1 and publishes v3 keeping both edits.
    let synced = lab.ok(&w1, &["sync"]);
    assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");
    let text = lab.read(&w1, "f.txt");
    assert!(text.contains("w1-line2"), "{text}");
    assert!(text.contains("w1-line3"), "{text}");
    assert!(
        text.contains("w2-line5"),
        "v2 must survive 3-way merge: {text}"
    );
    assert_eq!(synced["status"]["versions"], 3, "{synced}");
}

/// When files match the newest version `v2` after losing `aigit-work.json`,
/// `recall` identifies `v2` directly without republishing or conflicting.
#[test]
fn lost_state_matching_v2_tree_does_not_republish() {
    let lab = Lab::new("lost-state-match-v2");
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "two");
    lab.ok(&w1, &["publish"]);
    lab.set_line(&w1, "f.txt", 4, "four");
    let pub2 = lab.ok(&w1, &["publish"]);
    let v2 = pub2["published"].as_str().unwrap().to_string();
    let c1 = lab.change(&w1);

    fs::remove_file(work_json(&lab, &w1)).unwrap();
    let synced = lab.ok(&w1, &["sync"]);
    assert!(
        synced["published"].is_null(),
        "files already match v2: {synced}"
    );
    assert_eq!(synced["status"]["change"]["id"], c1.as_str());
    assert_eq!(synced["status"]["version"]["commit"], v2.as_str());
}

/// Losing `aigit-work.json` preserves center title & labels without `status`
/// recreating `aigit-work.json`; next plain `publish` keeps center metadata.
#[test]
fn lost_state_preserves_center_title_and_labels_without_status_write() {
    let lab = Lab::new("lost-state-meta");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "w1-v1");
    // Keep setup synchronous. A publish worker writing the missing cache
    // would be indistinguishable from `status` writing it.
    lab.quiet(
        &w1,
        &[
            "publish",
            "--title",
            "IMPORTANT-TITLE",
            "--label",
            "env=prod",
        ],
    );
    lab.quiet(&repo, &["queue", "run"]);
    let wf = work_json(&lab, &w1);
    fs::remove_file(&wf).unwrap();

    let st = lab.ok(&w1, &["status"]);
    assert!(!wf.exists(), "status must not recreate aigit-work.json");
    assert_eq!(st["status"]["change"]["title"], "IMPORTANT-TITLE", "{st}");
    assert_eq!(
        st["status"]["version"]["labels"],
        json!({"env": "prod"}),
        "{st}"
    );

    lab.set_line(&w1, "f.txt", 3, "w1-v2");
    let pub2 = lab.ok(&w1, &["publish"]);
    let c1 = pub2["status"]["change"]["id"].as_str().unwrap().to_string();
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["title"], "IMPORTANT-TITLE", "{shown}");
    assert_eq!(
        shown["version"]["labels"],
        json!({"env": "prod"}),
        "{shown}"
    );
}
