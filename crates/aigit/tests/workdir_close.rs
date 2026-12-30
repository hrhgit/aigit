//! A change ends by itself when the directory holds what main holds, also
//! when nobody runs `sync` there (docs/core/acceptance/README.md #154;
//! docs/core/workdir.md "改动什么时候开始和结束").

use crate::common::Lab;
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

// 目录被占着没跟上主干时改回去，照样关掉改动。否则改到一半的那一版一直算最新，
// 下一次落地就把它送上主干。
#[test]
fn publish_ends_a_change_taken_back_while_held_behind_main() {
    let lab = Lab::new("close-behind");
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.ok(&a, &["hold", "bg", "--for", "600"]);
    lab.set_line(&a, "f.txt", 2, "half done");
    lab.ok(&a, &["publish"]);
    lab.write(&b, "other.txt", "b\n");
    lab.ok(&b, &["land", "-m", "b"]);
    lab.settle();
    assert_ne!(lab.git(&a, &["rev-parse", "HEAD"]), lab.main());

    lab.set_line(&a, "f.txt", 2, "2");
    let r = lab.ok(&a, &["publish"]);
    assert_eq!(r["closed"], "empty", "{r}");
    assert!(r["change"].is_null() && r["version"].is_null(), "{r}");
    assert_eq!(open_changes(&lab), 0);

    // Edits after that start a new change, and only they land.
    lab.set_line(&a, "f.txt", 3, "three");
    lab.ok(&a, &["hold", "--release", "bg"]);
    lab.ok(&a, &["land", "-m", "a"]);
    lab.settle();
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.main_line("f.txt", 3), "three");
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

// S5: `aigit sync` 遵循与 `publish`/`catch_up` 一致的 `expect.queued: false`：
// 1) 落地请求还在队列中时在本地撤回文件跑 `sync`，不能把改动错关成 `empty`
//    （否则落地成功后 `aigit revert` 永远无法重开）；
// 2) 落地请求在 `waiting` 时，`sync` 同样保持改动打开。
#[test]
fn sync_does_not_close_change_with_in_flight_landing_or_waiting_entry() {
    // Case A: entry paused at `before_land` failpoint, local edit reverted, sync runs.
    let lab = Lab::new("s5-sync-landing");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "landing-v");
    let stopped = lab.run(
        &w1,
        &["land", "--no-wait"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "before_land")],
        None,
    );
    assert_eq!(stopped.code, 86, "{} {}", stopped.out, stopped.err);
    // Inspect via `op: "changes"` (`lab.change` runs `status` -> `queue_alarms` -> `op: "queue"` which runs `pass`).
    let open = lab
        .request(json!({"op": "changes", "open": true, "with": ["queue"]}))
        .json;
    let c1 = open["changes"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(open["changes"][0]["queue"]["state"], "queued", "{open}");

    // Revert local file to match main and run `sync`: must stay open while landing is in line.
    lab.git(&w1, &["checkout", "-q", "--", "f.txt"]);
    let synced = lab.quiet(&w1, &["sync"]);
    assert!(
        synced["closed"].is_null(),
        "sync must not close change as empty while landing is in line: {synced}"
    );
    assert_eq!(lab.quiet(&repo, &["show", &c1])["change"]["state"], "open");

    // Finish landing: `c1` was NOT misclosed as `empty` while landing was in line.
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

    let landing = lab.main();
    let rev = lab.request(json!({"op": "enqueue", "revert": landing}));
    assert_eq!(rev.code, 0, "{}", rev.out);
    let after_rev = lab.ok(&repo, &["show", &c1]);
    assert_eq!(
        after_rev["change"]["close_reason"], "reverted",
        "{after_rev}"
    );

    // Case B: `waiting` entry keeps change open when local edit is reverted and `sync` runs.
    let lab = Lab::new("s5-sync-waiting");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.plugin(
        "waiter",
        "cat >/dev/null\necho '{\"decision\":\"pending\",\"reason\":\"remote\"}'",
    );
    lab.name_plugin("aigit.preLand", "waiter");

    lab.set_line(&w1, "f.txt", 2, "remote-v");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    lab.git(&w1, &["checkout", "-q", "--", "f.txt"]);

    let synced = lab.quiet(&w1, &["sync"]);
    assert!(
        synced["closed"].is_null(),
        "sync must keep waiting change open: {synced}"
    );
    assert_eq!(open_changes(&lab), 1);
}

#[test]
fn stale_binding_after_close_forget_cannot_rebind() {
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
        // and saving `wd.forget()`.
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
        let landing = lab.main();
        let rev = lab.request(json!({"op": "enqueue", "revert": landing}));
        assert_eq!(rev.code, 0, "{}", rev.out);
        lab.quiet(&repo, &["queue", "run"]);
        if !follow_mode {
            let synced = lab.quiet(&w1, &["sync"]);
            assert!(synced["closed"].is_null(), "follow={follow_mode}: {synced}");
        }

        assert_eq!(
            lab.ok(&repo, &["show", &c1])["change"]["close_reason"],
            "reverted"
        );
        assert!(lab.quiet(&w1, &["status"])["status"].is_null());
        assert_eq!(lab.line(&w1, "f.txt", 2), "2");
    }
}
