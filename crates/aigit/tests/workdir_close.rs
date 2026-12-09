//! A change ends by itself when the directory holds what main holds, also
//! when nobody runs `sync` there (docs/core/acceptance.md #154;
//! docs/core/workdir.md "改动什么时候开始和结束").
mod common;

use common::Lab;
use serde_json::json;

fn open_changes(lab: &Lab) -> usize {
    lab.ok(&lab.repo(), &["ls"])["changes"]
        .as_array()
        .map_or(0, Vec::len)
}

// 154. 只用 publish 和落地请求的目录（aigit-agent 就是这样）：落地之后目录被带着
// 跟上主干时自动关掉改动（`landed`），后续 publish 不再记一个和主干一样的版本；
// 没跟上主干但改回去了或文件已与主干一致时，publish 同样自动关（`empty`/`landed`）；
// 落地请求还在路上时不关。
#[test]
fn publish_ends_a_change_that_is_all_in_main() {
    let lab = Lab::new("close-publish");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "two");
    let version = lab.ok(&a, &["publish"])["published"].clone();
    let change = lab.change(&a);

    // Asked, not yet landed: the files differ from main, nothing ends.
    let r = lab.request(json!({"op": "enqueue", "change": change, "version": version}));
    assert_eq!(r.code, 0, "{}", r.out);
    let r = lab.ok(&a, &["publish"]);
    assert!(r["closed"].is_null(), "{r}");

    // Landed, and main brought into the directory by the runner: `catch_up`
    // closes the change automatically, and a follow-up `publish` records nothing.
    lab.settle();
    lab.wait_until("the directory to catch up", || {
        lab.git(&a, &["rev-parse", "HEAD"]) == lab.main()
    });
    assert_eq!(open_changes(&lab), 0);
    let r = lab.ok(&a, &["publish"]);
    assert!(r["published"].is_null(), "{r}");
    let shown = lab.ok(&a, &["show", &change]);
    assert_eq!(shown["versions"], 1, "no version the same as main: {shown}");
    assert_eq!(shown["change"]["close_reason"], "landed");

    // Edits taken back: ends as empty.
    lab.set_line(&a, "f.txt", 3, "three");
    lab.ok(&a, &["publish"]);
    assert_eq!(open_changes(&lab), 1);
    lab.set_line(&a, "f.txt", 3, "3");
    let r = lab.ok(&a, &["publish", "--path", "f.txt"]);
    assert_eq!(r["closed"], "empty", "{r}");
    assert_eq!(open_changes(&lab), 0);
    let said = lab.text(&a, &["status"]);
    assert!(said.contains("没有进行中的改动"), "{said}");
}

// 154. 落地请求在等 hook（“还要等”）时，目录的文件就算已经和主干一样也不关：
// 那次请求的结果说了算。
#[test]
fn publish_keeps_a_change_with_a_landing_on_its_way() {
    let lab = Lab::new("close-waiting");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "two");
    let version = lab.ok(&a, &["publish"])["published"].clone();
    let change = lab.change(&a);
    lab.hook("echo '{\"decision\":\"pending\",\"reason\":\"later\"}'");
    lab.request(json!({"op": "enqueue", "change": change, "version": version}));
    lab.settle();
    // Edits taken back while it waits.
    lab.set_line(&a, "f.txt", 2, "2");
    let r = lab.ok(&a, &["publish"]);
    assert!(r["closed"].is_null(), "{r}");
    assert_eq!(open_changes(&lab), 1);
}

// S5: `aigit sync` 遵循与 `publish`/`catch_up` 一致的 `unless_queued = true`：
// 1) 落地请求已进入 `landing` 时在本地撤回文件跑 `sync`，不能把改动错关成 `empty`
//    （否则落地成功后 `aigit revert` 永远无法重开）；
// 2) 落地请求在 `waiting(ask_cancel:true)` 且插件拒绝取消时，`sync` 保持改动打开而不报 `cancel_refused`。
#[test]
fn sync_does_not_close_change_with_in_flight_landing_or_waiting_entry() {
    // Case A: entry stopped in `landing` (before_land failpoint), local edit reverted, sync runs.
    let lab = Lab::new("s5-sync-landing");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "landing-v");
    let enq = lab.quiet(&w1, &["land", "--no-wait"]);
    let c1 = enq["entry"]["change"].as_str().unwrap().to_string();

    let stopped = lab.run(
        &repo,
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "before_land")],
        None,
    );
    assert_eq!(stopped.code, 86, "{} {}", stopped.out, stopped.err);
    assert_eq!(
        lab.quiet(&repo, &["show", &c1])["queue"]["state"],
        "landing"
    );

    // Revert local file to match main and run `sync`: must stay open while landing is in flight.
    lab.git(&w1, &["checkout", "-q", "--", "f.txt"]);
    let synced = lab.quiet(&w1, &["sync"]);
    assert!(
        synced["closed"].is_null(),
        "sync must not close change as empty while landing is in flight: {synced}"
    );
    assert_eq!(lab.quiet(&repo, &["show", &c1])["change"]["state"], "open");

    // Finish landing: `c1` was NOT misclosed as `empty` while landing was in flight.
    // Once `w1` has the landed content and syncs, `c1` closes as `landed` and `revert` reopens it.
    lab.quiet(&repo, &["queue", "run"]);
    let after_land = lab.quiet(&repo, &["show", &c1]);
    assert_eq!(
        after_land["change"]["state"], "open",
        "c1 must stay open (not closed as empty): {after_land}"
    );
    lab.set_line(&w1, "f.txt", 2, "landing-v");
    let closed = lab.quiet(&w1, &["sync"]);
    assert_eq!(closed["closed"], "landed", "{closed}");
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "landed", "{shown}");

    let rev = lab.request(json!({"op": "revert", "change": c1}));
    assert_eq!(rev.code, 0, "{}", rev.out);
    lab.quiet(&repo, &["queue", "run"]);
    let after_rev = lab.ok(&repo, &["show", &c1]);
    assert_eq!(
        after_rev["change"]["state"], "open",
        "revert must reopen landed change instead of being blocked by false empty close: {after_rev}"
    );

    // Case B: `waiting` entry with `ask_cancel: true` where plugin denies cancellation.
    let lab = Lab::new("s5-sync-waiting-ask-cancel");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let script = "input=$(cat)\n\
        case \"$input\" in *'\"stage\":\"cancel\"'*) echo '{\"decision\":\"deny\",\"reason\":\"busy\"}'; exit 0;; esac\n\
        echo '{\"decision\":\"pending\",\"reason\":\"remote\",\"ask_cancel\":true}'";
    lab.plugin("holder", script);
    lab.name_plugin("aigit.preLand", "holder");

    lab.set_line(&w1, "f.txt", 2, "remote-v");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    lab.git(&w1, &["checkout", "-q", "--", "f.txt"]);

    let synced = lab.quiet(&w1, &["sync"]);
    assert!(
        synced["closed"].is_null(),
        "sync must keep waiting change open instead of failing with cancel_refused: {synced}"
    );
    assert_eq!(open_changes(&lab), 1);
}

// M22: `end_if_done` 在 `op:"close"` 落盘后、`aigit-work.json` 未落盘时崩溃（或断电丢失写盘），
// 随后 `aigit revert` 重开该改动并跑 `queue run` 或 `sync`，绝不能把刚重开的改动误关为 `empty`。
// 若之后在撤回提交之上真正发了新版再撤回本地修改，则照常自动关为 `empty`。
#[test]
fn revert_after_close_forget_crash_is_not_misclosed_as_empty() {
    for follow_mode in [true, false] {
        let lab = Lab::new(&format!("m22-close-forget-{follow_mode}"));
        if !follow_mode {
            lab.no_follow();
        }
        let repo = lab.repo();
        let w1 = lab.connect("w1");

        lab.set_line(&w1, "f.txt", 2, "v1-edit");
        lab.quiet(&w1, &["publish"]);
        let c1 = lab.change(&w1);
        let gitdir = std::path::PathBuf::from(lab.git(&w1, &["rev-parse", "--absolute-git-dir"]));
        let work_json = gitdir.join("aigit-work.json");
        let pre_forget = std::fs::read(&work_json).unwrap();

        // Land c1 and close it, then simulate crashing right between `op:"close"`
        // and saving `wd.forget()` (`close_forget` failpoint in non-follow mode,
        // and restoring pre-forget `aigit-work.json` in follow mode).
        lab.quiet(&w1, &["land", "--no-wait"]);
        if follow_mode {
            lab.quiet(&repo, &["queue", "run"]);
            assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "closed");
            std::fs::write(&work_json, &pre_forget).unwrap();
        } else {
            lab.quiet(&repo, &["queue", "run"]);
            let crashed = lab.run(
                &w1,
                &["sync"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_FAILPOINT", "close_forget"),
                ],
                None,
            );
            assert_eq!(crashed.code, 86, "{} {}", crashed.out, crashed.err);
            assert_eq!(lab.ok(&repo, &["show", &c1])["change"]["state"], "closed");
        }

        // Revert c1 on main so it reopens, then run queue/sync in w1.
        let rev = lab.request(json!({"op": "revert", "change": c1}));
        assert_eq!(rev.code, 0, "{}", rev.out);
        lab.quiet(&repo, &["queue", "run"]);
        if !follow_mode {
            let synced = lab.quiet(&w1, &["sync"]);
            assert!(synced["closed"].is_null(), "follow={follow_mode}: {synced}");
        }

        let shown = lab.ok(&repo, &["show", &c1]);
        assert_eq!(
            shown["change"]["state"], "open",
            "reopened change must not be misclosed as empty after close/forget crash (follow={follow_mode}): {shown}"
        );
        // w1 must have detached its stale pointer cleanly.
        assert!(
            lab.ok(&w1, &["status"])["status"].is_null(),
            "w1 must detach stale pointer to reopened c1 (follow={follow_mode})"
        );
    }

    // Legitimate follow-up published on/after the revert commit still auto-closes as empty when undone.
    let lab = Lab::new("m22-followup-after-revert");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "v1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    lab.ok(&repo, &["revert", &c1]);
    lab.settle();
    let rev_main = lab.main();
    // Publish a new version of reopened c1 on top of rev_main via request, attach w2 to it,
    // then undo w2's local edit back to rev_main: now it may close as `empty`.
    lab.set_line(&w2, "f.txt", 4, "v2-after-revert");
    let tree = {
        lab.git(&w2, &["add", "-A"]);
        lab.git(&w2, &["write-tree"])
    };
    let prev = lab.ok(&repo, &["show", &c1])["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let msg = format!("retry\n\nAigit-Change: {c1}\nAigit-Previous: {prev}\n");
    let v2 = lab.git(&repo, &["commit-tree", &tree, "-p", &rev_main, "-m", &msg]);
    let pub_r = lab.request(json!({
        "op": "publish", "change": c1, "commit": v2, "previous": prev,
    }));
    assert_eq!(pub_r.code, 0, "{}", pub_r.out);
    let gitdir2 = std::path::PathBuf::from(lab.git(&w2, &["rev-parse", "--absolute-git-dir"]));
    let wf2 = gitdir2.join("aigit-work.json");
    let mut st2: serde_json::Value = serde_json::from_slice(&std::fs::read(&wf2).unwrap()).unwrap();
    st2["change"] = json!(c1);
    st2["last_version"] = json!(v2);
    st2["last_tree"] = json!(tree);
    st2["last_base"] = json!(rev_main);
    std::fs::write(&wf2, serde_json::to_vec_pretty(&st2).unwrap()).unwrap();
    lab.git(&w2, &["checkout", "-q", "HEAD", "--", "f.txt"]);
    let closed = lab.ok(&w2, &["sync"]);
    assert_eq!(closed["closed"], "empty", "{closed}");
}
