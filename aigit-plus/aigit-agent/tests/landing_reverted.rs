//! Once-only notification of reverted landings (#196).
//! (docs/plan-revert.md §4-§5).
mod common;

use common::wake::{FakeAgy, agy_edit, agy_session_start, agy_stop, wake_token_raw, write_agy_log};
use common::{Scene, undelivered, wait_dir_caught_up, wait_for};
use serde_json::Value;
use std::fs;

fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        scene.aigit(&scene.repo, &["plugin", "run"])["running"] == false
    });
}

fn revert_and_deliver(scene: &Scene, target: &str, reason: &str) {
    let mut args = vec!["revert", target];
    if !reason.is_empty() {
        args.push("-m");
        args.push(reason);
    }
    let rev = scene.aigit(&scene.repo, &args);
    assert_eq!(rev["entry"]["state"], "landed", "{rev}");
    scene.settle();
    run_plugins(scene);
}

fn wake_text(req: &common::wake::RecordedReq) -> String {
    req.body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

// 1. Idle after landing -> reverted -> idle session woken once with exact wording, never repeated.
#[test]
fn idle_session_woken_once_when_own_landing_reverted() {
    let scene = Scene::new("rev-idle-wake", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let (code, tok) = wake_token_raw(&scene, &scene.repo, &["--json"]);
    assert_eq!(code, 0);
    let tok_json: Value = serde_json::from_str(&tok).unwrap();
    let token = tok_json["token"].as_str().unwrap().to_string();
    let agy = FakeAgy::start(token);
    write_agy_log(&scene, "cli-20261210_100000.log", "s-a", agy.port);
    write_agy_log(&scene, "cli-20261210_100001.log", "s-b", agy.port);

    // Both `a` and `b` are idle; `a` landed `f.txt` first.
    agy_session_start(&scene, "a", "s-a");
    agy_session_start(&scene, "b", "s-b");
    agy_stop(&scene, "b", "s-b", true, false);
    agy_edit(&scene, "a", "s-a", "f.txt", "one\nfrom-a\nthree\n");
    agy_stop(&scene, "a", "s-a", true, false);
    wait_dir_caught_up(&scene, "a");
    wait_dir_caught_up(&scene, "b");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\nfrom-a\nthree\n")
    );
    assert_eq!(scene.state("a")["session"]["idle"]["state"], "idle");
    assert_eq!(scene.state("b")["session"]["idle"]["state"], "idle");

    // Revert L1 with a custom reason: `a` is woken once; `b` is NOT woken (other dir's landing).
    revert_and_deliver(&scene, &l1, "主干测试未通过");
    wait_for("idle wake received", || agy.count() >= 1);

    let reqs = agy.take();
    assert_eq!(
        reqs.len(),
        1,
        "only origin dir `a` should be woken: {reqs:?}"
    );
    assert_eq!(reqs[0].body["cascadeId"], "s-a");
    let text = wake_text(&reqs[0]);
    assert!(text.contains("被撤回了：主干测试未通过。"), "{text}");
    assert!(text.contains("改到的文件：`f.txt`。"), "{text}");
    assert!(text.contains(&format!("用 `git show {l1}` 看")), "{text}");
    // Re-running plugins and hooks must NOT repeat the wake or message, and must not re-land.
    run_plugins(&scene);
    assert_eq!(agy.count(), 0);
    assert_eq!(
        fs::read_to_string(scene.dir("a").join("f.txt")).unwrap(),
        "one\ntwo\nthree\n"
    );
    let stop_again = agy_stop(&scene, "a", "s-a", true, false);
    assert!(Scene::said(&stop_again).is_empty(), "{stop_again}");
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));
    // Unrelated dir `b` has no reverted todos.
    assert!(undelivered(&scene, "b").is_empty());
}

// 2. Mid-turn revert does not interrupt tool calls; spoken once at TurnEnd boundary.
// 4. While editing another file (`g.txt`), the message still lists the reverted file (`f.txt`).
#[test]
fn mid_turn_revert_speaks_at_turn_end_listing_reverted_files_only() {
    let scene = Scene::new("rev-midturn", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");

    // Land `f.txt` cleanly.
    scene.edit("a", "s1", "f.txt", "one\nfrom-l1\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    // Start a new turn editing a DIFFERENT file `g.txt`.
    scene.prompt("a", "s1");
    let edit_g = scene.edit("a", "s1", "g.txt", "g-edit-1\n");
    assert!(Scene::said(&edit_g).is_empty(), "{edit_g}");

    // Revert L1 mid-turn.
    revert_and_deliver(&scene, &l1, "回退 f.txt");
    wait_dir_caught_up(&scene, "a");
    // Main’s revert is visible in `a/f.txt`, alongside `g.txt` edits.
    assert_eq!(
        fs::read_to_string(scene.dir("a").join("f.txt")).unwrap(),
        "one\ntwo\nthree\n"
    );

    // Subsequent mid-turn tool calls (read and edit on `g.txt`) must NOT interrupt!
    let read_out = scene.read("a", "s1");
    assert!(Scene::said(&read_out).is_empty(), "{read_out}");
    let edit_g2 = scene.edit("a", "s1", "g.txt", "g-edit-2\n");
    assert!(Scene::said(&edit_g2).is_empty(), "{edit_g2}");
    assert!(
        undelivered(&scene, "a").is_empty(),
        "mid-turn must not hang reverted todo before boundary"
    );

    // TurnEnd boundary: does NOT silently re-land `f.txt`, blocks Stop to deliver todo listing `f.txt`.
    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    let said = Scene::said(&stop1);
    assert!(said.contains("被撤回了：回退 f.txt。"), "{said}");
    assert!(said.contains("`f.txt`"), "{said}");
    assert!(
        !said.contains("`g.txt`"),
        "must list reverted files only: {said}"
    );
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

    assert_eq!(scene.on_main("g.txt").as_deref(), Some("g-edit-2\n"));
    // Another Stop sees no edits and no second notification.
    let stop2 = scene.stop("a", "s1", Some(0), false);
    assert!(stop2.is_null(), "must not repeat reverted todo: {stop2}");
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));
    // Manually recovering the original bytes is an ordinary edit at the next boundary.
    let original = scene.git(&scene.repo, &["show", &format!("{l1}:f.txt")]);
    scene.prompt("a", "s1");
    scene.edit("a", "s1", "f.txt", &format!("{original}\n"));
    let stop = scene.stop("a", "s1", Some(0), false);
    assert!(!Scene::said(&stop).contains("被撤回了"));
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\nfrom-l1\nthree\n")
    );
}

// A session ended before the revert. The next session hears it on startup.
#[test]
fn case8_session_ended_before_revert_delivers_in_next_session() {
    let scene = Scene::new("rev-ended", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "one\ns1-work\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    scene.session_end("a", "s1");

    revert_and_deliver(&scene, &l1, "s1 改动回退");
    wait_dir_caught_up(&scene, "a");
    assert!(
        common::alarm_kinds(&scene, "a")
            .iter()
            .any(|k| k == "session_ended"),
        "ended session with undelivered revert todo should raise session_ended alarm"
    );

    let start = scene.session_start("a", "s2");
    let said = Scene::said(&start);
    assert!(said.contains(&format!("git show {l1}")), "{start}");
    assert!(!Scene::said(&scene.stop("a", "s2", Some(0), false)).contains("被撤回了"));
    scene.session_end("a", "s2");
    assert!(!Scene::said(&scene.session_start("a", "s3")).contains("被撤回了"));
}

#[test]
fn batch_revert_to_wakes_all_three_idle_dirs_after_background_spread() {
    let scene = Scene::new("rev-batch-wake", &["a", "b", "c"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let (code, tok) = wake_token_raw(&scene, &scene.repo, &["--json"]);
    assert_eq!(code, 0);
    let token = serde_json::from_str::<Value>(&tok).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let agy = FakeAgy::start(token);
    for (i, sid) in ["s-a", "s-b", "s-c"].iter().enumerate() {
        write_agy_log(&scene, &format!("cli-20261210_10000{i}.log"), sid, agy.port);
    }
    let init = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    for (dir, sid, file, body) in [
        ("a", "s-a", "a.txt", "a-v1\n"),
        ("b", "s-b", "b.txt", "b-v1\n"),
        ("c", "s-c", "c.txt", "c-v1\n"),
    ] {
        agy_session_start(&scene, dir, sid);
        agy_edit(&scene, dir, sid, file, body);
        agy_stop(&scene, dir, sid, true, false);
        wait_dir_caught_up(&scene, dir);
    }
    for dir in ["a", "b", "c"] {
        wait_dir_caught_up(&scene, dir);
        assert_eq!(scene.state(dir)["session"]["idle"]["state"], "idle");
    }

    // Run `aigit revert --to <init>` ONLY — do NOT manually call `queue run` or
    // `plugin run`; rely on real background `kick_runner` -> `spread` -> `plugin::kick`!
    let rev = scene.aigit(&scene.repo, &["revert", "--to", &init, "-m", "批量退回"]);
    assert_eq!(rev["entry"]["state"], "landed", "{rev}");

    wait_for("all 3 idle origin sessions woken", || agy.count() >= 3);
    let reqs = agy.take();
    let mut ids: Vec<String> = reqs
        .iter()
        .filter_map(|r| r.body["cascadeId"].as_str().map(str::to_string))
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["s-a", "s-b", "s-c"], "all 3 dirs woken: {reqs:?}");
    for r in &reqs {
        assert!(wake_text(r).contains("被撤回了：批量退回。"), "{r:?}");
    }
}
