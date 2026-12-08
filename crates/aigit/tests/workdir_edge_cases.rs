//! Edge cases for read-only request reconciliation (#13), workdir local state (#9),
//! and unified change-origin tracking (#19).
mod common;

use common::{Lab, MAIN};
use serde_json::json;

/// Create a landing commit directly on `refs/aigit/main` without going through
/// the center's queue (simulating remote fetch/push to `refs/aigit/main`).
fn advance_main_with_landing(lab: &Lab, change: &str, version: &str) -> String {
    let repo = lab.repo();
    let main = lab.main();
    let tree = lab.git(&repo, &["rev-parse", &format!("{version}^{{tree}}")]);
    let msg = format!("external land\n\nAigit-Change: {change}\nAigit-Version: {version}\n");
    let commit = lab.git(&repo, &["commit-tree", &tree, "-p", &main, "-m", &msg]);
    lab.git(&repo, &["update-ref", MAIN, &commit]);
    commit
}

// #13: 只读请求 changes / show / latest 在 refs/aigit/main 被外部更新后自动核对主干。
#[test]
fn readonly_requests_reconcile_main_updates() {
    for op in ["changes", "show", "latest"] {
        let lab = Lab::new(&format!("ro-rec-{op}"));
        lab.no_follow();
        let w = lab.connect("w1");
        lab.set_line(&w, "f.txt", 2, "two");
        let p = lab.quiet(&w, &["publish"]);
        let change = lab.change(&w);
        let version = p["published"].as_str().unwrap().to_string();

        // Advance `refs/aigit/main` directly with a landing commit (SQLite `last_main` is stale).
        let landed_main = advance_main_with_landing(&lab, &change, &version);

        match op {
            "changes" => {
                let r = lab.request(json!({"op": "changes", "all": false}));
                assert_eq!(r.code, 0, "{}", r.out);
                let items = r.json["changes"].as_array().unwrap();
                assert_eq!(items.len(), 1, "{items:?}");
                assert_eq!(items[0]["landed"], 1, "changes must reconcile: {}", r.out);
            }
            "show" => {
                let r = lab.request(json!({"op": "show", "id": change}));
                assert_eq!(r.code, 0, "{}", r.out);
                assert_eq!(r.json["main"], landed_main.as_str(), "{}", r.out);
                assert_eq!(
                    r.json["landed"][0]["main"],
                    landed_main.as_str(),
                    "show must reconcile: {}",
                    r.out
                );
            }
            "latest" => {
                // Close the change first, then put a revert commit directly on `refs/aigit/main`
                // so reconciling reopens the change; `latest` must observe the reopened state.
                let r = lab.request(json!({"op": "show", "id": change}));
                assert_eq!(r.code, 0, "{}", r.out);
                let r = lab.request(json!({"op": "close", "change": change, "reason": "landed"}));
                assert_eq!(r.code, 0, "{}", r.out);

                let repo = lab.repo();
                let prev_tree =
                    lab.git(&repo, &["rev-parse", &format!("{landed_main}~1^{{tree}}")]);
                let msg = format!("external revert\n\nAigit-Revert: {landed_main}\n");
                let rev = lab.git(
                    &repo,
                    &["commit-tree", &prev_tree, "-p", &landed_main, "-m", &msg],
                );
                lab.git(&repo, &["update-ref", MAIN, &rev]);

                let r = lab.request(json!({"op": "latest", "ids": [change]}));
                assert_eq!(r.code, 0, "{}", r.out);
                assert_eq!(
                    r.json["changes"][0]["change"]["state"], "open",
                    "latest must reconcile reopened change: {}",
                    r.out
                );
            }
            _ => unreachable!(),
        }
    }
}

// #9-1: 改动被外部 close 后，工作目录文件未再修改时再次 publish 应另开新改动，不能卡死在 published: null。
#[test]
fn publish_recovers_after_external_close_without_new_edits() {
    let lab = Lab::new("pub-ext-close");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let first = lab.ok(&w, &["publish"]);
    let c1 = first["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(first["published"].is_string(), "{first}");

    // Close the change from outside without touching `w`.
    lab.ok(&lab.repo(), &["close", &c1]);

    // Running `publish` again without editing any file must open a new change.
    let second = lab.ok(&w, &["publish"]);
    assert!(
        second["published"].is_string(),
        "must publish a new change instead of getting stuck: {second}"
    );
    let c2 = second["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(c2, c1, "must open a fresh change: {second}");
    assert_eq!(second["status"]["change"]["state"], "open", "{second}");
}

// #9-2: 改动已被外部关闭，或首次发布崩溃从未入库时，文件回到主干内容后不能误报 closed。
#[test]
fn end_if_done_does_not_misreport_closed_for_already_closed_or_missing_change() {
    // Case A: closed from elsewhere, then files reverted to match main.
    let lab = Lab::new("done-already-closed");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let c1 = lab.change(&w);
    lab.ok(&lab.repo(), &["close", &c1]);
    lab.set_line(&w, "f.txt", 2, "2");

    let r = lab.ok(&w, &["publish"]);
    assert!(
        r["closed"].is_null(),
        "must not misreport closing an already-closed change: {r}"
    );
    assert!(r["published"].is_null(), "{r}");
    assert!(r["status"].is_null(), "local state must be forgotten: {r}");

    // Case B: local state remembers a change id that never reached the center.
    let lab = Lab::new("done-missing-change");
    let w = lab.connect("w1");
    let gitdir = lab.git(&w, &["rev-parse", "--absolute-git-dir"]);
    std::fs::write(
        std::path::Path::new(&gitdir).join("aigit-work.json"),
        r#"{"change":"0123456789abcdef0123456789abcdef"}"#,
    )
    .unwrap();

    let r = lab.ok(&w, &["sync"]);
    assert!(
        r["closed"].is_null(),
        "must not misreport closing a nonexistent change: {r}"
    );
    assert!(r["status"].is_null(), "local state must be forgotten: {r}");
}

// #9-3: `base()` 因用户手动切走 HEAD 清理 `merging` 时，同步按冲突标记清理 `unresolved`，不再永久阻塞跟随。
#[test]
fn base_clearing_merging_also_clears_resolved_unresolved_list() {
    let lab = Lab::new("base-clear-unres");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    // Advance main once so there is an earlier ancestor M0 before M1.
    let m0 = lab.main();
    lab.write(&w2, "seed.txt", "seed\n");
    lab.ok(&w2, &["land"]);
    lab.ok(&w1, &["sync"]);

    // Create a conflict on f.txt line 5 and run `aigit merge` in w1 to populate merging + unresolved.
    lab.set_line(&w1, "f.txt", 5, "w1 five");
    lab.set_line(&w2, "f.txt", 5, "w2 five");
    lab.ok(&w2, &["land"]);
    let merged = lab.ok(&w1, &["merge"]);
    assert_eq!(merged["unresolved"], json!(["f.txt"]), "{merged}");

    // User manually resets w1 back to M0 (not a descendant of merging.head), wiping conflict markers.
    lab.git(&w1, &["reset", "-q", "--hard", &m0]);

    let st = lab.ok(&w1, &["status"]);
    assert_eq!(
        st["unresolved"],
        json!([]),
        "unresolved must be cleared once markers are gone and merging is discarded: {st}"
    );

    // Re-enable follow: a new landing must now be able to spread into w1 (not stuck in midway()).
    lab.git(&lab.repo(), &["config", "--unset", "aigit.follow"]);
    lab.write(&w2, "after.txt", "after\n");
    lab.ok(&w2, &["land"]);
    lab.settle();
    assert_eq!(
        lab.git(&w1, &["rev-parse", "HEAD"]),
        lab.main(),
        "w1 must no longer be blocked from catching up"
    );
}
