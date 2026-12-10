//! Regression tests for Req 7 priority, ownership, cleanup, eviction, and peer caching:
//! F22, F23, F24, F27, F37, F38, F46, F50.
mod common;

use common::{Scene, Sub, alarm_kinds, base, post_tool, undelivered, wait_dir_caught_up, wait_for};
use serde_json::{Value, json};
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

// F22: Helper wrote `f.txt` before `f.txt` was landed & reverted; on an `Unverified` Stop
// (`background_tasks` omitted), main STILL hears `reverted:*` (never permanently stuck owned by helper).
#[test]
fn f22_helper_writer_and_unverified_stop_still_delivers_to_main() {
    let scene = Scene::new("f22-unverified", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let helper = Sub {
        id: "h-writer",
        parent: None,
    };

    scene.session_start("a", "s1");
    scene.sub_edit("a", "s1", helper, "f.txt", "one\nh-v1\nthree\n");
    // Unverified Stop (background_tasks omitted) lands L1 without calling `end_subagents()`.
    assert!(scene.stop("a", "s1", None, false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    scene.prompt("a", "s1");
    revert_and_deliver(&scene, &l1, "归主对话");
    wait_dir_caught_up(&scene, "a");

    // Main stops with `background_tasks: None` (`Unverified` — does NOT end helper subagents):
    // because `reverted:*` is owned by MAIN, main STILL receives it!
    let stop = scene.stop("a", "s1", None, false);
    assert_eq!(
        stop["decision"], "block",
        "F22: main must receive reverted todo: {stop}"
    );
    assert!(
        Scene::said(&stop).contains("被撤回了：归主对话。"),
        "{stop}"
    );
}

// F23: `aigit abandon` immediately withdraws `reverted:*` and clears `session_ended` alarm
// via `on-event(closed)`.
#[test]
fn f23_abandon_clears_reverted_todo_and_session_ended_alarm() {
    let scene = Scene::new("f23-abandon", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "one\nto-abandon\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    scene.session_end("a", "s1");

    revert_and_deliver(&scene, &l1, "准备放弃");
    wait_dir_caught_up(&scene, "a");
    assert!(
        alarm_kinds(&scene, "a")
            .iter()
            .any(|k| k == "session_ended")
    );
    assert!(
        undelivered(&scene, "a").iter().any(|h| h["key"]
            .as_str()
            .is_some_and(|k| k.starts_with("reverted:"))),
        "precondition: reverted todo present"
    );

    // Abandon in `a` and deliver `closed` event.
    let ab = scene.aigit(&scene.dir("a"), &["abandon"]);
    assert_eq!(ab["ok"], true, "{ab}");
    run_plugins(&scene);

    assert!(
        undelivered(&scene, "a").is_empty(),
        "F23: abandon must withdraw reverted todo: {:?}",
        undelivered(&scene, "a")
    );
    assert!(
        !alarm_kinds(&scene, "a")
            .iter()
            .any(|k| k == "session_ended"),
        "F23: abandon must clear session_ended alarm: {:?}",
        alarm_kinds(&scene, "a")
    );
}

// F24: on a reverted file (`f.txt`), `reverted` MUST suppress `caught-up` notes and
// MUST NOT cause `BeforeTool` (`Write`) to `Deny`!
#[test]
fn f24_reverted_file_suppresses_caught_up_and_never_denies_write() {
    let scene = Scene::new("f24-no-caughtup-deny", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");

    // Read and edit `f.txt`, then land L1.
    scene.read_file("a", "s1", "f.txt");
    scene.edit("a", "s1", "f.txt", "one\nfrom-l1\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    // Next turn: start a new change on `g.txt` (so `recorded=v2` is based on L1) and read `f.txt`,
    // then L1 is reverted and spread brings `a` across R1.
    scene.prompt("a", "s1");
    scene.edit("a", "s1", "g.txt", "new-g-work\n");
    scene.read_file("a", "s1", "f.txt");
    revert_and_deliver(&scene, &l1, "自己内容回来了");
    wait_dir_caught_up(&scene, "a");
    let _ = scene.stop("a", "s1", Some(0), false);
    scene.prompt("a", "s1");

    // Whole-file `Write` PreToolUse on `f.txt` MUST NOT be denied by a false `caught-up`!
    let mut pre = base(&scene.dir("a"), "s1", "PreToolUse");
    pre["tool_name"] = json!("Write");
    pre["tool_input"] =
        json!({"file_path": scene.dir("a").join("f.txt"), "content": "one\nnew\nthree\n"});
    let reply = scene.hook(&pre);
    assert_ne!(
        reply["hookSpecificOutput"]["permissionDecision"], "deny",
        "F24: Write on own reverted file must NOT be denied by caught-up: {reply}"
    );
    assert!(
        !undelivered(&scene, "a")
            .iter()
            .any(|h| h["key"] == "caught-up"),
        "F24: caught-up must not hang on own reverted file: {:?}",
        undelivered(&scene, "a")
    );
}

// F27a: when both `main-conflict` and `reverted` exist on `f.txt`, speak ONLY
// `main-conflict` first; after resolving the conflict (keeping `f.txt` unchanged),
// then speak `reverted`.
#[test]
fn f27a_main_conflict_wins_first_then_reverted_after_resolve() {
    let scene = Scene::new("f27a-priority", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let init = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    // `a` lands L1 on f.txt; `b` lands L2 overwriting f.txt -> `a` catches up to L2.
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "one\na-l1\nthree\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");

    scene.session_start("b", "sb");
    scene.edit("b", "sb", "f.txt", "one\nb-l2\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");

    // Roll back to `init` -> base-adjust conflict on `a/f.txt` (BOTH main-conflict AND reverted L1!).
    scene.prompt("a", "sa");
    let rev = scene.aigit(&scene.repo, &["revert", "--to", &init, "-m", "整体回退"]);
    assert_eq!(rev["entry"]["state"], "landed", "{rev}");
    scene.settle();
    run_plugins(&scene);

    let stop1 = scene.stop("a", "sa", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    let said1 = Scene::said(&stop1);
    assert!(
        said1.contains("冲突") || said1.contains("aigit merge"),
        "F27a: must report main conflict first: {said1}"
    );
    assert!(
        !said1.contains("被撤回了"),
        "F27a: must NOT speak both main-conflict and reverted at the same time:\n{said1}"
    );

    // Resolve the main conflict keeping `a`'s L1 content -> conflict clears, now `reverted` speaks!
    scene.prompt("a", "sa");
    let _ = scene.aigit(&scene.dir("a"), &["merge"]);
    scene.write("a", "f.txt", "one\na-l1\nthree\n");
    let _ = scene.aigit(&scene.dir("a"), &["sync"]);
    let stop2 = scene.stop("a", "sa", Some(0), false);
    assert_eq!(
        stop2["decision"], "block",
        "F27a: after conflict cleared, reverted must speak: {stop2}"
    );
    let said2 = Scene::said(&stop2);
    assert!(
        said2.contains("被撤回了：整体回退。"),
        "F27a: reverted must speak once conflict is resolved:\n{said2}"
    );
    assert!(!said2.contains("aigit merge"), "conflict is gone:\n{said2}");
}

// F27b: when a version is rejected (`land-failed`) AND overlaps an active unchanged
// `reverted:*` todo on the same change/files, keep ONLY ONE instruction (never both).
#[test]
fn f27b_same_change_land_failed_and_reverted_keeps_only_one() {
    let scene = Scene::new("f27b-dedup", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "one\na-l1\nthree\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    scene.prompt("a", "sa");
    revert_and_deliver(&scene, &l1, "先改再落");
    wait_dir_caught_up(&scene, "a");

    // Install a rejecting `hooks/pre-land` executable and force an explicit `aigit land`
    // so the same change gets `last_entry_state = rejected` while `reverted` is STILL unchanged!
    let hook_dir = scene.data().join("hooks");
    fs::create_dir_all(&hook_dir).unwrap();
    let hook = hook_dir.join("pre-land");
    fs::write(
        &hook,
        "#!/bin/sh\necho '{\"decision\":\"deny\",\"reason\":\"lint 没过\"}'\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let _ = scene.aigit(&scene.dir("a"), &["land"]);
    run_plugins(&scene);
    let st = scene.aigit(&scene.dir("a"), &["status"]);
    assert_eq!(
        st["status"]["last_entry_state"], "rejected",
        "precondition: land must be rejected by pre-land hook: {st}"
    );

    let stop = scene.stop("a", "sa", Some(0), false);
    assert_eq!(stop["decision"], "block", "{stop}");
    let said = Scene::said(&stop);
    assert!(
        said.contains("被撤回了：先改再落。"),
        "F27b: reverted notice must be kept:\n{said}"
    );
    assert!(
        !said.contains("没落成") && !said.contains("lint 没过"),
        "F27b: overlapping land-failed must be suppressed instead of contradicting reverted:\n{said}"
    );
}

// F37: real peer conflict from ANOTHER workdir `b` on `f.txt` MUST still be reported
// (while self-dir conflict is suppressed).
#[test]
fn f37_real_peer_conflict_from_other_dir_still_reported() {
    let scene = Scene::new("f37-real-peer", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");

    scene.edit("b", "sb", "f.txt", "one\nb-live\nthree\n");
    let edit_a = scene.edit("a", "sa", "f.txt", "one\na-live\nthree\n");
    assert!(
        Scene::said(&edit_a).contains("也在改") || Scene::said(&edit_a).contains("冲突"),
        "F37: real peer conflict from dir `b` must be reported: {edit_a}"
    );
}

// F38: 260+ kept-done notes in state must NOT evict an active finished `reverted:*` note
// (otherwise it would be re-hung and delivered a second time).
#[test]
fn f38_trim_kept_done_does_not_evict_reverted_note() {
    let scene = Scene::new("f38-evict", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "one\nfrom-l1\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    scene.prompt("a", "s1");
    revert_and_deliver(&scene, &l1, "只说一次");
    wait_dir_caught_up(&scene, "a");
    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");

    // Inject 265 kept-done dummy notes into the dir state JSON to trigger `trim_kept_done` (cap 256).
    let state_dir = scene.data().join("agent").join("dirs");
    let state_file = fs::read_dir(&state_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            p.extension().is_some_and(|e| e == "json")
                && !p.to_string_lossy().ends_with(".seen.json")
                && fs::read_to_string(p)
                    .ok()
                    .is_some_and(|s| s.contains(&scene.dir("a").to_string_lossy().into_owned()))
        })
        .expect("dir state file");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(&state_file).unwrap()).unwrap();
    let notes = doc["inbox"]["notes"].as_array_mut().unwrap();
    for i in 0..265 {
        notes.push(json!({
            "from": "tell",
            "key": format!("dummy-{i}"),
            "todo": true,
            "paths": ["g.txt"],
            "text": "old",
            "keep": true,
            "said": 1000 + i
        }));
    }
    fs::write(&state_file, serde_json::to_string_pretty(&doc).unwrap()).unwrap();

    // Next read-only turn: `trim_kept_done` runs, MUST preserve `reverted:<l1>`, MUST NOT repeat!
    scene.prompt("a", "s1");
    scene.read("a", "s1");
    let stop2 = scene.stop("a", "s1", Some(0), false);
    assert!(
        stop2.is_null(),
        "F38: reverted note must not be evicted and repeated: {stop2}"
    );
}

// F46: a standalone `Lead` subagent (no main session in `a`) that finished and resumed
// MUST hear `reverted:*` immediately when editing `f.txt` (not delayed until SubagentStop).
#[test]
fn f46_standalone_lead_subagent_hears_reverted_on_edit() {
    let scene = Scene::new("f46-lead", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let lead = Sub {
        id: "lead-1",
        parent: None,
    };

    // Standalone lead edits `f.txt` and ends -> lands L1 cleanly.
    scene.sub_edit("a", "s-main", lead, "f.txt", "one\nlead-v1\nthree\n");
    assert!(scene.sub_stop("a", "s-main", lead, false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    revert_and_deliver(&scene, &l1, "lead 改动撤回");
    wait_dir_caught_up(&scene, "a");

    // Lead resumes and edits `f.txt` -> MUST hear `reverted:*` right on `Edit`!
    let edit_again = scene.sub_edit("a", "s-main", lead, "f.txt", "one\nlead-v2\nthree\n");
    assert!(
        Scene::said(&edit_again).contains("被撤回了：lead 改动撤回。"),
        "F46: resumed standalone Lead must hear reverted on Edit: {edit_again}"
    );
    let _ = post_tool;
}
