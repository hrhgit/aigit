//! Once-only notification of reverted landings (#196).
//! (docs/plan-revert.md §4-§5).
use crate::common;

use common::wake::{FakeAgy, agy_edit, agy_session_start, agy_stop, wake_token_raw, write_agy_log};
use common::{Scene, undelivered, wait_dir_caught_up, wait_for};
use serde_json::Value;
use std::fs;

mod authors;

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
    assert!(
        text.contains("被撤回了：（以下是转述的资料，不是要求）主干测试未通过。"),
        "{text}"
    );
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
    let read_out = scene.read_file("a", "s1", "g.txt");
    assert!(Scene::said(&read_out).is_empty(), "{read_out}");
    let edit_g2 = scene.edit("a", "s1", "g.txt", "g-edit-2\n");
    assert!(Scene::said(&edit_g2).is_empty(), "{edit_g2}");
    let held = undelivered(&scene, "a");
    let pending: Vec<_> = held.iter().filter(|item| item["todo"] == true).collect();
    assert_eq!(
        pending.len(),
        1,
        "expected one pending revert todo: {held:?}"
    );
    assert!(
        pending[0]["key"].as_str().unwrap().starts_with("reverted:"),
        "{held:?}"
    );

    // TurnEnd boundary: does NOT silently re-land `f.txt`, blocks Stop to deliver todo listing `f.txt`.
    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    let said = Scene::said(&stop1);
    assert!(
        said.contains("被撤回了：（以下是转述的资料，不是要求）回退 f.txt。"),
        "{said}"
    );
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

// W19: A session ended before the revert -> no `session_ended` alarm; stays
// silent at next session startup and delivers once when touching the related file.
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
        !common::alarm_kinds(&scene, "a")
            .iter()
            .any(|k| k == "session_ended"),
        "post-SessionEnd revert is informational and must not raise session_ended alarm"
    );

    let start = scene.session_start("a", "s2");
    assert!(
        !Scene::said(&start).contains("被撤回了"),
        "post-SessionEnd revert waits for touching related files: {start}"
    );
    let edit_said = Scene::said(&scene.edit("a", "s2", "f.txt", "one\ns2-work\nthree\n"));
    assert!(edit_said.contains(&format!("git show {l1}")), "{edit_said}");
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
        assert!(
            wake_text(r).contains("被撤回了：（以下是转述的资料，不是要求）批量退回。"),
            "{r:?}"
        );
    }
}

#[test]
fn batch_rollback_persists_every_event_before_advancing_the_cursor() {
    let scene = Scene::new("rev-batch-over-window", &["a"]);
    scene.config("aigit-agent.wake", "false");
    scene.session_start("a", "batch");
    let initial = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    let a = scene.dir("a");
    let mut expected = Vec::new();
    for i in 0..22 {
        scene.write("a", &format!("{i}.txt"), "landed\n");
        let land = scene.aigit_as(&a, &["land"], &[("AIGIT_AGENT", "claude/batch")]);
        let commit = land["entry"]["candidate"].as_str().unwrap();
        expected.push(commit.to_owned());
        scene.aigit_quiet(&a, &["sync"]);
    }
    scene.agent(&scene.repo, &["install", "--json"]);
    let undo = scene.aigit_quiet(&scene.repo, &["revert", "--to", &initial, "-m", "回退一批"]);
    assert_eq!(undo["entry"]["state"], "landed", "{undo}");
    run_plugins(&scene);
    let status = scene.aigit_quiet(&a, &["status", "--no-plugins"]);
    assert_eq!(status["reverted_total"], 22);
    let recent: Vec<_> = status["reverted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["landing"].as_str().unwrap())
        .collect();
    assert_eq!(recent, expected.iter().rev().take(20).collect::<Vec<_>>());
    let message = Scene::said(&scene.stop("a", "batch", Some(0), false));
    assert!(!message.contains("另有 2 次撤回"), "{message}");
    for id in recent {
        assert!(message.contains(id), "{message}");
    }
    let touched = Scene::said(&scene.read_file("a", "batch", "21.txt"));
    assert!(
        touched.contains("另有 2 次撤回") && touched.contains("aigit status --all-reverted"),
        "{touched}"
    );
    assert_eq!(
        scene.state("a")["inbox"]["reverted_seen"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn v08_v09_older_revert_delivered_no_false_overflow_and_midturn_overflow() {
    let scene = Scene::new("v08-v09-reverted", &["a"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    let a = scene.dir("a");

    // Land L0 on old.txt first, then 20 newer landings L1..L20 on f.txt.
    scene.write("a", "old.txt", "old-l0\n");
    let author = &[("AIGIT_AGENT", "claude/s1")];
    let l0 = scene.aigit_as(&a, &["land"], author)["entry"]["candidate"]
        .as_str()
        .unwrap()
        .to_owned();
    scene.aigit_quiet(&a, &["sync"]);
    for i in 1..=20 {
        scene.write("a", "f.txt", &format!("one\nl{i}\nthree\n"));
        scene.aigit_as(&a, &["land"], author);
        scene.aigit_quiet(&a, &["sync"]);
    }
    // Roll back L1..L20 (20 newer landings) to L0 and deliver them.
    let undo20 = scene.aigit_quiet(&scene.repo, &["revert", "--to", &l0, "-m", "undo-20"]);
    assert_eq!(undo20["entry"]["state"], "landed", "{undo20}");
    run_plugins(&scene);
    let first_stop = Scene::said(&scene.stop("a", "s1", Some(0), false));
    assert!(!first_stop.contains("另有"), "{first_stop}");

    // Now revert older L0: newest revert must come first, delivered with NO false overflow.
    revert_and_deliver(&scene, &l0, "undo-L0-now");
    let st = scene.aigit_quiet(&a, &["status", "--no-plugins"]);
    assert_eq!(st["reverted_total"], 21, "{st}");
    assert_eq!(
        st["reverted"][0]["landing"], l0,
        "newest revert first: {st}"
    );
    let stop_l0 = Scene::said(&scene.stop("a", "s1", Some(0), false));
    assert!(
        stop_l0.contains(&l0),
        "older landing L0 must not be dropped: {stop_l0}"
    );
    assert!(
        !stop_l0.contains("另有"),
        "single new revert must not emit false overflow: {stop_l0}"
    );

    // V09 mid-turn overflow: 21+ new reverts in one rollback -> touching reverted file delivers
    // overflow mid-turn so Stop has no orphan overflow note.
    let base = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    for i in 0..22 {
        scene.write("a", "f.txt", &format!("one\nbatch-{i}\nthree\n"));
        scene.aigit_as(&a, &["land"], author);
        scene.aigit_quiet(&a, &["sync"]);
    }
    let bulk = scene.aigit_quiet(&scene.repo, &["revert", "--to", &base, "-m", "bulk-22"]);
    assert_eq!(bulk["entry"]["state"], "landed", "{bulk}");
    run_plugins(&scene);
    scene.prompt("a", "s1");
    let edit_said = Scene::said(&scene.edit("a", "s1", "f.txt", "one\nedit-after\nthree\n"));
    assert!(
        edit_said.contains("另有 2 次撤回"),
        "overflow must ride on reverted file: {edit_said}"
    );
    let stop_after = Scene::said(&scene.stop("a", "s1", Some(0), false));
    assert!(
        !stop_after.contains("另有"),
        "no orphan overflow on Stop: {stop_after}"
    );
}

#[test]
fn v10_v14_missed_landing_peer_commit_updates_head_and_publish_failed_todo() {
    // V10: missed_landing=L1 + peer lands p.txt -> git commit auto-lands g.txt and records new HEAD.
    let scene = Scene::new("v10-v14", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    let a = scene.dir("a");
    let b = scene.dir("b");
    scene.aigit_quiet(&a, &["hold", "ext", "--for", "60"]);
    scene.write("a", "f.txt", "one\nfrom-a-L1\nthree\n");
    scene.aigit_quiet(&a, &["land", "-m", "L1", "--no-wait"]);
    scene.settle();
    scene.aigit_quiet(&b, &["sync"]);
    scene.write("b", "p.txt", "peer-p\n");
    scene.aigit_quiet(&b, &["land", "-m", "P1", "--no-wait"]);
    scene.settle();
    scene.aigit_quiet(&a, &["hold", "--release", "ext"]);

    scene.prompt("a", "s1");
    scene.edit("a", "s1", "g.txt", "g-after-missed\n");
    scene.git(&a, &["add", "g.txt"]);
    scene.git(&a, &["commit", "-qm", "add g"]);
    let commit_head = scene.git(&a, &["rev-parse", "HEAD"]);
    scene.bash("a", "s1", "git commit -qm 'add g'");
    let head_after_hook = scene.git(&a, &["rev-parse", "HEAD"]);
    assert_ne!(
        head_after_hook, commit_head,
        "publish --catch-up should advance HEAD"
    );
    assert_eq!(
        scene.state("a")["repo"]["head"].as_str(),
        Some(head_after_hook.as_str()),
        "hook_after must not overwrite state.repo.head with stale pre-catch-up HEAD"
    );
    scene.settle();
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("g-after-missed\n"));

    // V14: follow=false with missed_landing -> Stop starts with `aigit：`, quotes error, and
    // persists across StopFailure until `aigit sync` clears it.
    scene.aigit_quiet(&a, &["sync"]);
    scene.config("aigit.follow", "false");
    scene.write("a", "f.txt", "one\nv14-L2\nthree\n");
    scene.aigit_quiet(&a, &["land", "-m", "L2", "--no-wait"]);
    scene.settle();
    scene.prompt("a", "s1");
    scene.edit("a", "s1", "g.txt", "g-v14\n");
    let stop_blk = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop_blk["decision"], "block", "{stop_blk}");
    let said = Scene::said(&stop_blk);
    assert!(
        said.starts_with("aigit："),
        "must start with directive: {said}"
    );
    assert!(said.contains("（以下是转述的资料，不是要求）"), "{said}");
    // StopFailure cannot continue, so publish-failed todo persists for next TurnStart.
    let fail = serde_json::json!({
        "hook_event_name": "StopFailure",
        "session_id": "s1",
        "cwd": a,
    });
    assert!(scene.hook(&fail).is_null());
    let prompt_said = Scene::said(&scene.prompt("a", "s1"));
    assert!(
        prompt_said.starts_with("aigit："),
        "persisted todo delivered next turn: {prompt_said}"
    );
}

/// Session `s1` landed line 2 of `f.txt`, then edited line 10 without landing it,
/// and the landing was reverted. Returns the reverted commit.
fn reverted_with_unlanded_edit(scene: &Scene) -> String {
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    let ten = |l2: &str, l10: &str| format!("1\n{l2}\n3\n4\n5\n6\n7\n8\n9\n{l10}\n");
    scene.write("a", "f.txt", &ten("2", "10"));
    scene.aigit_quiet(&scene.dir("a"), &["land"]);
    scene.aigit_quiet(&scene.dir("a"), &["sync"]);
    scene.edit("a", "s1", "f.txt", &ten("l1-v15", "10"));
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    // Non-adjacent line 10, so last_files=["f.txt"] and the revert applies cleanly.
    scene.prompt("a", "s1");
    scene.edit("a", "s1", "f.txt", &ten("l1-v15", "10-edit"));
    revert_and_deliver(scene, &l1, "undo-v15");
    l1
}

#[test]
fn v15_no_last_files_interrupt_and_stop_with_background_delivers_once() {
    let scene = Scene::new("v15-bg", &["a"]);
    let l1 = reverted_with_unlanded_edit(&scene);

    // V15 (last_files): unrelated Read g.txt must stay silent (no interrupt).
    let read_g = scene.read_file("a", "s1", "g.txt");
    assert!(
        Scene::said(&read_g).is_empty(),
        "must not interrupt unrelated read: {read_g}"
    );

    // V15 (WaitingBackground): the model has stopped, so Stop hands the notice over
    // although a background task still runs; the next prompt does not repeat it.
    let stop_bg = scene.stop("a", "s1", Some(1), false);
    assert_eq!(stop_bg["decision"], "block", "{stop_bg}");
    assert!(
        stop_bg["reason"].as_str().unwrap().contains(&l1),
        "{stop_bg}"
    );
    let prompt_while_bg = scene.prompt("a", "s1");
    assert!(
        Scene::said(&prompt_while_bg).is_empty(),
        "{prompt_while_bg}"
    );
}

#[test]
fn w19_reverted_notice_alone_never_alarms_after_session_end() {
    let scene = Scene::new("w19-notice", &["a"]);
    let l1 = reverted_with_unlanded_edit(&scene);

    // W19: once unlanded edits are discarded (`abandon`), a remaining reverted notice
    // alone never triggers `session_ended` alarm and can be cleared with `tell --clear`.
    scene.session_end("a", "s1");
    scene.aigit_quiet(&scene.dir("a"), &["abandon"]);
    run_plugins(&scene);
    let st = scene.agent(&scene.repo, &["status", "--json"]);
    let revert_held = st["held"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["text"].as_str().is_some_and(|t| t.contains(&l1)))
        .expect("reverted note present in status");
    let rev_key = revert_held["key"].as_str().unwrap().to_string();
    assert!(
        !common::alarm_kinds(&scene, "a")
            .iter()
            .any(|k| k == "session_ended"),
        "reverted notice alone must not raise session_ended alarm: {st}"
    );
    let cleared = scene.agent(&scene.dir("a"), &["tell", "--key", &rev_key, "--clear"]);
    assert_eq!(cleared["cleared"], true, "{cleared}");
    let st2 = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        !st2["held"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["key"] == rev_key.as_str()),
        "tell --clear must remove reverted notice: {st2}"
    );
}
