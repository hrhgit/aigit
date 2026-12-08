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
