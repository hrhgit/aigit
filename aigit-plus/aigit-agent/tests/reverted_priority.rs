//! Regression tests for Req 7 priority, ownership, cleanup, eviction, and peer caching:
//! F22, F23, F24, F27, F37, F38, F46, F50.
mod common;

use common::{Scene, Sub, undelivered, wait_dir_caught_up, wait_for};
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

#[test]
fn r32_revert_between_last_tool_and_session_end_creates_a_todo() {
    let scene = Scene::new("r32-ended", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "one\noriginal\nthree\n");
    let entry = scene.aigit_quiet(&scene.dir("a"), &["land"]);
    scene.settle();
    scene.aigit_quiet(
        &scene.repo,
        &[
            "revert",
            entry["entry"]["candidate"].as_str().unwrap(),
            "-m",
            "会话中途撤回",
        ],
    );
    scene.settle();
    scene.session_end("a", "s1");
    let held = undelivered(&scene, "a");
    assert!(
        held.iter().any(|h| h.to_string().contains("会话中途撤回")),
        "{held:?}"
    );
}
