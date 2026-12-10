//! Reverted-landing notification and unchanged-reland suppression in `aigit-agent`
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
    assert!(
        text.contains("内容还在这个目录里，现在是没落地的修改（`f.txt`）。"),
        "{text}"
    );
    assert!(
        text.contains("改好以后照常落地；不要了就把它从文件里去掉。"),
        "{text}"
    );
    // Forbidden internal words must not appear.
    for bad in ["改动", "版本", "队列"] {
        assert!(!text.contains(bad), "forbidden word {bad} in {text}");
    }

    // Re-running plugins and hooks must NOT repeat the wake or message, and must not re-land.
    run_plugins(&scene);
    assert_eq!(agy.count(), 0);
    assert_eq!(
        fs::read_to_string(scene.dir("a").join("f.txt")).unwrap(),
        "one\nfrom-a\nthree\n"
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
    // Reverted content is back in `a/f.txt`, alongside `g.txt` edits.
    assert_eq!(
        fs::read_to_string(scene.dir("a").join("f.txt")).unwrap(),
        "one\nfrom-l1\nthree\n"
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

    // Following Stop without new edits does NOT repeat the todo and still does NOT auto-land.
    let stop2 = scene.stop("a", "s1", Some(0), false);
    assert!(stop2.is_null(), "must not repeat reverted todo: {stop2}");
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));
}

// 3. Session ended before revert: next session hears it by normal rules (silent at SessionStart,
// spoken when touching reverted file or at TurnEnd).
#[test]
fn session_ended_before_revert_delivers_in_next_session() {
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

    // New session s2 starts: SessionStart only gives the normal commit reminder.
    let start = scene.session_start("a", "s2");
    assert!(!Scene::said(&start).contains("被撤回了"), "{start}");

    // Touching an unrelated file stays silent mid-turn; TurnEnd hands over the todo.
    let edit_g = scene.edit("a", "s2", "g.txt", "g-in-s2\n");
    assert!(!Scene::said(&edit_g).contains("被撤回了"), "{edit_g}");
    let stop = scene.stop("a", "s2", Some(0), false);
    assert_eq!(stop["decision"], "block", "{stop}");
    assert!(
        Scene::said(&stop).contains("被撤回了：s1 改动回退。"),
        "{stop}"
    );
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

    // Twin case: next session edits the reverted file itself -> delivered immediately on that edit.
    let scene2 = Scene::new("rev-ended-touch", &["a"]);
    scene2.agent(&scene2.repo, &["install", "--json"]);
    scene2.session_start("a", "s1");
    scene2.edit("a", "s1", "f.txt", "one\ns1-work\nthree\n");
    assert!(scene2.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene2, "a");
    let l2 = scene2.git(&scene2.repo, &["rev-parse", "refs/aigit/main"]);
    scene2.session_end("a", "s1");
    revert_and_deliver(&scene2, &l2, "直接编辑触发");
    wait_dir_caught_up(&scene2, "a");

    scene2.session_start("a", "s2");
    let edit_f = scene2.edit("a", "s2", "f.txt", "one\ns2-edit\nthree\n");
    assert!(
        Scene::said(&edit_f).contains("被撤回了：直接编辑触发。"),
        "editing reverted file in new session must deliver todo on that tool call: {edit_f}"
    );
}

// 5. Auto-land suppression (Req 6): unchanged Stop and `git commit` do not
// auto-land; editing the reverted file unblocks TurnEnd; explicit `aigit land`
// bypasses the auto-land gate.
#[test]
fn unchanged_gate_blocks_turn_end_and_commit_until_edited_or_explicit_land() {
    // 5a: unchanged Stop blocked -> edit reverted file unblocks -> next Stop lands.
    {
        let scene = Scene::new("rev-hold-edit", &["a"]);
        scene.agent(&scene.repo, &["install", "--json"]);
        scene.session_start("a", "s1");
        scene.edit("a", "s1", "f.txt", "one\nv1\nthree\n");
        assert!(scene.stop("a", "s1", Some(0), false).is_null());
        wait_dir_caught_up(&scene, "a");
        let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

        // Revert while `s1` is in a fresh turn so `Stop` delivers the todo.
        scene.prompt("a", "s1");
        revert_and_deliver(&scene, &l1, "先撤回");
        wait_dir_caught_up(&scene, "a");
        let stop1 = scene.stop("a", "s1", Some(0), false);
        assert_eq!(stop1["decision"], "block", "{stop1}");
        assert!(
            Scene::said(&stop1).contains("被撤回了：先撤回。"),
            "{stop1}"
        );

        // Next turn: read only, no file writes -> Stop must NOT auto-land.
        scene.prompt("a", "s1");
        scene.read("a", "s1");
        assert!(scene.stop("a", "s1", Some(0), false).is_null());
        scene.settle();
        assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

        // Next turn: edit the reverted file -> gate opens -> Stop lands!
        scene.prompt("a", "s1");
        scene.edit("a", "s1", "f.txt", "one\nv1-fixed\nthree\n");
        assert!(scene.stop("a", "s1", Some(0), false).is_null());
        scene.settle();
        run_plugins(&scene);
        assert_eq!(
            scene.on_main("f.txt").as_deref(),
            Some("one\nv1-fixed\nthree\n")
        );
        assert!(undelivered(&scene, "a").is_empty());
    }

    // 5b: `git commit` of unchanged reverted content does NOT bypass the gate;
    // explicit `aigit land` DOES bypass it.
    {
        let scene = Scene::new("rev-hold-commit", &["a"]);
        scene.agent(&scene.repo, &["install", "--json"]);
        scene.session_start("a", "s1");
        scene.edit("a", "s1", "f.txt", "one\nv1\nthree\n");
        assert!(scene.stop("a", "s1", Some(0), false).is_null());
        wait_dir_caught_up(&scene, "a");
        let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

        scene.prompt("a", "s1");
        revert_and_deliver(&scene, &l1, "再核对");
        wait_dir_caught_up(&scene, "a");
        let stop_b = scene.stop("a", "s1", Some(0), false);
        assert_eq!(stop_b["decision"], "block", "{stop_b}");
        assert!(
            Scene::said(&stop_b).contains("被撤回了：再核对。"),
            "{stop_b}"
        );

        // Committing unchanged reverted content via git must NOT auto-land.
        scene.prompt("a", "s1");
        scene.git(&scene.dir("a"), &["add", "f.txt"]);
        scene.git(&scene.dir("a"), &["commit", "-qm", "reland confirmed"]);
        let bash_out = scene.bash("a", "s1", "git commit -m 'reland confirmed'");
        assert!(Scene::said(&bash_out).is_empty(), "{bash_out}");
        scene.settle();
        assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

        // Explicit `aigit land` bypasses the agent auto-land gate and lands cleanly.
        let land = scene.aigit(&scene.dir("a"), &["land"]);
        assert_eq!(land["ok"], true, "{land}");
        scene.settle();
        run_plugins(&scene);
        assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\nv1\nthree\n"));
        assert!(undelivered(&scene, "a").is_empty());
    }
}

// 6. Removing every reverted file back to main withdraws an active `reverted:*` todo
// (F54: asserts the todo IS hung first, stays active while `added.txt` remains, and
// withdraws only once both `f.txt` and `added.txt` match main).
#[test]
fn matching_files_to_main_withdraws_reverted_todo() {
    let scene = Scene::new("rev-match-main", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "one\ntemp\nthree\n");
    scene.edit("a", "s1", "added.txt", "new file\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    scene.session_end("a", "s1");

    revert_and_deliver(&scene, &l1, "不需要了");
    wait_dir_caught_up(&scene, "a");
    assert!(
        undelivered(&scene, "a").iter().any(|h| h["key"]
            .as_str()
            .is_some_and(|k| k.starts_with("reverted:"))),
        "precondition: reverted todo must be hung before removal: {:?}",
        undelivered(&scene, "a")
    );

    // New session restores `f.txt` to main, keeping `added.txt` still present:
    // `added.txt` still holds reverted content, so CLI reports `modified` (not `removed`),
    // and touching `f.txt` delivers the todo right on that edit.
    scene.session_start("a", "s2");
    scene.prompt("a", "s2");
    let edit_f = scene.edit("a", "s2", "f.txt", "one\ntwo\nthree\n");
    assert!(
        Scene::said(&edit_f).contains("被撤回了：不需要了。"),
        "{edit_f}"
    );
    let st_mid = scene.aigit(&scene.dir("a"), &["status"]);
    assert_eq!(st_mid["reverted"][0]["content"], "modified", "{st_mid}");

    // Delete `added.txt` too: now every file of L1 matches main -> `removed` & Stop is clean.
    fs::remove_file(scene.dir("a").join("added.txt")).unwrap();
    scene.bash("a", "s2", "rm added.txt");
    let stop = scene.stop("a", "s2", Some(0), false);
    assert!(
        stop.is_null(),
        "withdrawn reverted todo must not block Stop: {stop}"
    );
    let st_after = scene.aigit(&scene.dir("a"), &["status"]);
    assert!(
        st_after["reverted"]
            .as_array()
            .is_some_and(|a| a.is_empty() || a[0]["content"] == "removed"),
        "reverted must be cleared/removed once files match main: {st_after}"
    );
    assert!(undelivered(&scene, "a").is_empty());
}

// 7. Origin directory is never told "另一个工作目录也在改" for its own reverted change,
// and does not hear the revert before catching up past the revert commit.
#[test]
fn no_self_peer_conflict_and_wait_until_crossed_before_telling() {
    let scene = Scene::new("rev-no-self-peer", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "one\nfrom-c1\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    // Turn off auto-follow so `a` hasn't crossed the revert commit yet.
    scene.config("aigit.follow", "false");
    scene.prompt("a", "s1");
    revert_and_deliver(&scene, &l1, "暂缓合入");

    // Before crossing R1: Stop must NOT speak the revert yet!
    let pre_stop = scene.stop("a", "s1", Some(0), false);
    assert!(
        !Scene::said(&pre_stop).contains("被撤回了"),
        "must wait until dir crosses revert commit: {pre_stop}"
    );

    // While `c1` is still open & detached in kernel, editing `f.txt` opens `c2` and
    // triggers a kernel peer conflict between `c2` and `c1` (same dir!).
    // `aigit-agent` must suppress the false "另一个工作目录也在改" warning.
    scene.prompt("a", "s1");
    let edit_c2 = scene.edit("a", "s1", "f.txt", "one\nfrom-c1\nthree-more\n");
    assert!(
        !Scene::said(&edit_c2).contains("另一个工作目录也在改"),
        "must not warn self as another workdir: {edit_c2}"
    );

    // Once `a` syncs across R1, `a/f.txt` keeps BOTH `from-c1` and `three-more`, and
    // `Stop` delivers the revert todo naming `f.txt`.
    let synced = scene.aigit(&scene.dir("a"), &["sync"]);
    assert_eq!(synced["ok"], true, "{synced}");
    assert_eq!(
        fs::read_to_string(scene.dir("a").join("f.txt")).unwrap(),
        "one\nfrom-c1\nthree-more\n"
    );
    let post_stop = scene.stop("a", "s1", Some(0), false);
    assert_eq!(post_stop["decision"], "block", "{post_stop}");
    let said = Scene::said(&post_stop);
    assert!(
        said.contains("被撤回了：暂缓合入。") && said.contains("`f.txt`"),
        "{post_stop}"
    );
}

// 8. Live batch `revert --to` across 3 idle dirs (Case 9): background `spread`
// finishes before `on-event` runs (via `kick_runner` deferring `plugin::kick`),
// so all 3 idle origin sessions receive their wake deterministically with no
// polling loop in `aigit-agent`.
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
