//! Content returns to the origin workdir when a landing is reverted
//! (docs/plan-revert.md; cases 1-6 from docs/multi/revert-findings.md).
mod binding;
mod blocking;
#[path = "../common/mod.rs"]
mod common;
mod multi;
mod paths;

use common::{Lab, landed};
use serde_json::{Value, json};
use std::path::Path;

pub(crate) fn show(lab: &Lab, change: &str) -> Value {
    lab.quiet(&lab.repo(), &["show", change])
}

pub(crate) fn open_detached_for_dir(lab: &Lab, dir: &Path) -> Vec<Value> {
    let gitdir = lab.git(dir, &["rev-parse", "--absolute-git-dir"]);
    let dir_id = std::fs::read_to_string(Path::new(&gitdir).join("aigit-dir-id"))
        .unwrap()
        .trim()
        .to_string();
    let ans = lab.request(json!({
        "op": "changes",
        "open": true,
        "dir_id": dir_id,
        "with": ["dir"],
    }));
    ans.json["changes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c["dir"]["attached"].as_bool() != Some(true))
        .collect()
}

pub(crate) fn has_conflict_markers(text: &str) -> bool {
    text.contains("<<<<<<<") || text.contains("=======") || text.contains(">>>>>>>")
}

// Case 1: idle after land -> revert -> content stays, rebinds to c1, status prompts revert.
#[test]
fn case1_idle_after_land_keeps_content_and_rebinds() {
    let lab = Lab::new("rb-case1");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    lab.set_line(&w1, "f.txt", 2, "jia-1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    assert!(lab.ok(&w1, &["status"])["status"].is_null());

    assert!(landed(&lab.ok(&repo, &["revert", &c1])));
    lab.settle();

    // w1 keeps reverted content; unrelated w2 reverts to main.
    let f1 = lab.read(&w1, "f.txt");
    assert!(!has_conflict_markers(&f1), "{f1}");
    assert_eq!(lab.line(&w1, "f.txt", 2), "jia-1");
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");

    // w1 rebound to c1; status does not claim "已落地" and shows the revert prompt.
    let st = lab.ok(&w1, &["status"]);
    assert_eq!(st["status"]["change"]["id"], c1.as_str(), "{st}");
    let text = lab.text(&w1, &["status"]);
    assert!(
        text.contains("已撤回，可以接着改或者 aigit abandon"),
        "{text}"
    );
    assert!(!text.contains("已落地"), "{text}");

    // Publishing/syncing re-attaches c1 in the kernel, leaving zero detached open changes.
    let synced = lab.ok(&w1, &["sync"]);
    assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");
    assert!(open_detached_for_dir(&lab, &w1).is_empty());
    assert_eq!(show(&lab, &c1)["dir"]["attached"], true);
}

// Case 2: uncommitted edits on same file (other line & same line) -> reverted content stays.
#[test]
fn case2_uncommitted_same_file_edits_keep_reverted_content() {
    // 2a: editing another line in the same file.
    {
        let lab = Lab::new("rb-case2-otherline");
        let repo = lab.repo();
        let w1 = lab.connect("w1");

        lab.set_line(&w1, "f.txt", 2, "jia-1");
        let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();

        lab.set_line(&w1, "f.txt", 5, "jia-line5");
        assert!(landed(&lab.ok(&repo, &["revert", &c1])));
        lab.settle();

        let f = lab.read(&w1, "f.txt");
        assert!(!has_conflict_markers(&f), "{f}");
        assert_eq!(lab.line(&w1, "f.txt", 2), "jia-1");
        assert_eq!(lab.line(&w1, "f.txt", 5), "jia-line5");

        let synced = lab.ok(&w1, &["sync"]);
        assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");
        assert_eq!(lab.line(&w1, "f.txt", 2), "jia-1");
        assert_eq!(lab.line(&w1, "f.txt", 5), "jia-line5");
        assert!(open_detached_for_dir(&lab, &w1).is_empty());
    }

    // 2b: editing the same line in the same file.
    {
        let lab = Lab::new("rb-case2-sameline");
        let repo = lab.repo();
        let w1 = lab.connect("w1");

        lab.set_line(&w1, "f.txt", 2, "jia-1");
        let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();

        lab.set_line(&w1, "f.txt", 2, "jia-1-refined");
        assert!(landed(&lab.ok(&repo, &["revert", &c1])));
        lab.settle();

        let f = lab.read(&w1, "f.txt");
        assert!(!has_conflict_markers(&f), "{f}");
        assert_eq!(lab.line(&w1, "f.txt", 2), "jia-1-refined");

        let synced = lab.ok(&w1, &["sync"]);
        assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");
        assert_eq!(lab.line(&w1, "f.txt", 2), "jia-1-refined");
        assert!(open_detached_for_dir(&lab, &w1).is_empty());
    }
}

// Case 3: published new change c2 and local git commit both preserve reverted content.
#[test]
fn case3_published_new_change_and_local_commit_preserved() {
    // 3a: published c2 on another line of the same file -> c1 closes as `closed`, both lines kept.
    {
        let lab = Lab::new("rb-case3-c2");
        let repo = lab.repo();
        let w1 = lab.connect("w1");

        lab.set_line(&w1, "f.txt", 2, "jia-1");
        let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();

        lab.set_line(&w1, "f.txt", 5, "jia-c2");
        lab.ok(&w1, &["publish"]);
        let c2 = lab.change(&w1);
        assert_ne!(c2, c1);

        assert!(landed(&lab.ok(&repo, &["revert", &c1])));
        lab.settle();

        let f = lab.read(&w1, "f.txt");
        assert!(!has_conflict_markers(&f), "{f}");
        assert_eq!(lab.line(&w1, "f.txt", 2), "jia-1");
        assert_eq!(lab.line(&w1, "f.txt", 5), "jia-c2");
        assert_eq!(
            lab.ok(&w1, &["status"])["status"]["change"]["id"],
            c2.as_str()
        );

        let synced = lab.ok(&w1, &["sync"]);
        assert_eq!(synced["status"]["change"]["id"], c2.as_str(), "{synced}");
        assert_eq!(show(&lab, &c1)["change"]["state"], "closed");
        assert_eq!(show(&lab, &c1)["change"]["close_reason"], "closed");
        assert!(open_detached_for_dir(&lab, &w1).is_empty());
    }

    // 3b: local git commit + uncommitted edit survive crossing revert without conflict markers.
    {
        let lab = Lab::new("rb-case3-commit");
        let repo = lab.repo();
        let w1 = lab.connect("w1");

        lab.set_line(&w1, "f.txt", 2, "jia-1");
        let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();

        lab.set_line(&w1, "f.txt", 5, "local-commit-line");
        lab.git(&w1, &["commit", "-am", "local work"]);
        lab.set_line(&w1, "f.txt", 7, "uncommitted-line");

        assert!(landed(&lab.ok(&repo, &["revert", &c1])));
        lab.settle();
        let synced = lab.ok(&w1, &["sync"]);
        assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");

        let f = lab.read(&w1, "f.txt");
        assert!(!has_conflict_markers(&f), "{f}");
        assert_eq!(lab.line(&w1, "f.txt", 2), "jia-1");
        assert_eq!(lab.line(&w1, "f.txt", 5), "local-commit-line");
        assert_eq!(lab.line(&w1, "f.txt", 7), "uncommitted-line");
        assert!(open_detached_for_dir(&lab, &w1).is_empty());
    }
}

// Case 4: editing another file (c2) when c1 is reverted -> c1 content stays, c1 auto-closes.
#[test]
fn case4_editing_other_file_keeps_reverted_content_and_closes_old_change() {
    let lab = Lab::new("rb-case4");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.write(&w1, "a.txt", "a-from-c1\n");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    lab.write(&w1, "b.txt", "b-from-c2\n");
    lab.ok(&w1, &["publish"]);
    let c2 = lab.change(&w1);
    assert_ne!(c2, c1);

    assert!(landed(&lab.ok(&repo, &["revert", &c1])));
    lab.settle();

    assert_eq!(lab.read(&w1, "a.txt"), "a-from-c1\n");
    assert_eq!(lab.read(&w1, "b.txt"), "b-from-c2\n");
    assert_eq!(
        lab.ok(&w1, &["status"])["status"]["change"]["id"],
        c2.as_str()
    );
    assert_eq!(show(&lab, &c1)["change"]["state"], "closed");
    assert_eq!(show(&lab, &c1)["change"]["close_reason"], "closed");
    assert!(open_detached_for_dir(&lab, &w1).is_empty());
}

// Case 5: revert blocked by later landings -> error lists blocking landings newest-to-oldest.
#[test]
fn case5_revert_blocked_reports_blocking_landings() {
    let lab = Lab::new("rb-case5");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");

    lab.set_line(&w1, "f.txt", 2, "v1");
    lab.ok(&w1, &["publish", "--title", "first landing"]);
    let c1 = lab.change(&w1);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();

    lab.set_line(&w2, "f.txt", 2, "v2");
    lab.ok(&w2, &["publish", "--title", "second landing"]);
    let c2 = lab.change(&w2);
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    let l2 = lab.main();

    lab.set_line(&w3, "f.txt", 2, "v3");
    lab.ok(&w3, &["publish", "--title", "third landing"]);
    let c3 = lab.change(&w3);
    assert!(landed(&lab.ok(&w3, &["land"])));
    lab.settle();
    let l3 = lab.main();

    // JSON mode checks `data.blocking` newest-to-oldest.
    let res = lab.run(&repo, &["revert", &c1], &[], None);
    assert_ne!(res.code, 0, "{} {}", res.out, res.err);
    let blocking = res.json["data"]["blocking"]
        .as_array()
        .unwrap_or_else(|| panic!("expected data.blocking: {}", res.out));
    assert_eq!(blocking.len(), 2, "{}", res.out);
    assert_eq!(blocking[0]["commit"], l3.as_str());
    assert_eq!(blocking[0]["change"], c3.as_str());
    assert_eq!(blocking[0]["title"], "third landing");
    assert_eq!(blocking[1]["commit"], l2.as_str());
    assert_eq!(blocking[1]["change"], c2.as_str());
    assert_eq!(blocking[1]["title"], "second landing");

    // Text mode prints blocking landings right after the conflict message.
    let combined = lab.text(&repo, &["revert", &c1]);
    assert!(
        combined.contains("后来改过同一个文件的落地（先撤最上面的那个）："),
        "{combined}"
    );
    let pos3 = combined.find(&l3[..8]).expect(&combined);
    let pos2 = combined.find(&l2[..8]).expect(&combined);
    assert!(
        pos3 < pos2,
        "newest blocking landing must appear first: {combined}"
    );
    assert!(combined.contains("third landing"), "{combined}");
    assert!(combined.contains("second landing"), "{combined}");
}

// Case 6: (6a) re-enqueueing reverted version closes c1 as `landed`;
// (6b) later conflicting landing on main blocks w1 catch-up and `aigit merge` resolves it.
#[test]
fn case6_re_enqueue_closes_and_later_conflict_merges() {
    // 6a: re-enqueue on unchanged main -> lands and auto-closes c1.
    {
        let lab = Lab::new("rb-case6a");
        let repo = lab.repo();
        let w1 = lab.connect("w1");

        lab.set_line(&w1, "f.txt", 2, "v1");
        let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();
        let ver = show(&lab, &c1)["landed"][0]["version"]
            .as_str()
            .unwrap()
            .to_string();

        assert!(landed(&lab.ok(&repo, &["revert", &c1])));
        lab.settle();
        assert_eq!(
            lab.ok(&w1, &["status"])["status"]["change"]["id"],
            c1.as_str()
        );

        let enq = lab.request(json!({"op": "enqueue", "change": c1, "version": ver}));
        assert_eq!(enq.code, 0, "{}", enq.out);
        lab.settle();

        assert_eq!(lab.line(&repo, "f.txt", 2), "v1");
        assert_eq!(lab.line(&w1, "f.txt", 2), "v1");
        let shown = show(&lab, &c1);
        assert_eq!(shown["change"]["state"], "closed", "{shown}");
        assert_eq!(shown["change"]["close_reason"], "landed", "{shown}");
        assert!(lab.ok(&w1, &["status"])["status"].is_null());
    }

    // 6b: after revert, w2 lands conflicting change on same file -> w1 stays put, `aigit merge` has real conflict.
    {
        let lab = Lab::new("rb-case6b");
        let repo = lab.repo();
        let w1 = lab.connect("w1");
        let w2 = lab.connect("w2");

        lab.set_line(&w1, "f.txt", 2, "jia-v1");
        let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();

        assert!(landed(&lab.ok(&repo, &["revert", &c1])));
        lab.settle();
        let r1 = lab.main();
        assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), r1);
        assert_eq!(lab.line(&w1, "f.txt", 2), "jia-v1");

        // w2 lands a conflicting edit on f.txt line 2.
        lab.set_line(&w2, "f.txt", 2, "yi-v2");
        assert!(landed(&lab.ok(&w2, &["land"])));
        lab.settle();
        let l2 = lab.main();
        assert_ne!(l2, r1);

        // w1 did NOT overwrite its reverted content; `sync` points to `aigit merge`.
        assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), r1);
        assert_eq!(lab.line(&w1, "f.txt", 2), "jia-v1");
        let st_text = lab.text(&w1, &["status"]);
        assert!(st_text.contains("和主干冲突：f.txt"), "{st_text}");
        let sync_text = lab.text(&w1, &["sync"]);
        assert!(sync_text.contains("aigit merge"), "{sync_text}");

        // Running `aigit merge` in w1 actually merges and exposes the conflict markers.
        let merged = lab.run(&w1, &["merge"], &[], None);
        let content = lab.read(&w1, "f.txt");
        assert!(
            merged.json["unresolved"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
                && has_conflict_markers(&content),
            "merge should have conflict to resolve: {} / {content}",
            merged.out
        );
        assert!(
            content.contains("jia-v1") && content.contains("yi-v2"),
            "{content}"
        );
    }
}
