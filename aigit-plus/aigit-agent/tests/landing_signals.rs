//! The mid-turn landing trigger (a check that passed), background-hold landing
//! parity, same-version rejection deduplication across all triggers, and
//! boundary-only rejection delivery.

use crate::common;

use common::{
    Scene, WAIT_LIMIT, assert_idle_unconfirmed, base, post_tool, wait_center_idle, wait_for,
};
use serde_json::{Value, json};
use std::fs;

fn newest(scene: &Scene) -> Option<(String, String)> {
    scene.queue().first().map(|e| {
        (
            e["version"].as_str().unwrap_or("").to_string(),
            e["state"].as_str().unwrap_or("").to_string(),
        )
    })
}

fn held(scene: &Scene, dir: &str) -> bool {
    scene.aigit(&scene.dir(dir), &["hold", "--list"])["held"] == true
}

fn has_key_prefix(st: &Value, prefix: &str) -> bool {
    st["held"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|w| w["key"].as_str().is_some_and(|k| k.starts_with(prefix)))
}

fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        let out = scene.aigit(&scene.repo, &["plugin", "run"]);
        out["running"] == false
    });
}

/// Background-running TurnEnd lands, keeps the background hold intact, blocks
/// main from catching up into the directory, and leaves the session idle,
/// unconfirmed, without continuing.
#[test]
fn background_turn_end_lands_keeps_hold_and_blocks_catch_up() {
    let scene = Scene::new("bg-turn-end-land", &["a", "b", "c"]);
    let a = scene.dir("a");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn from_bg_turn() {}\n");

    let mut bg = post_tool(
        &a,
        "sa",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg-1"});
    scene.hook(&bg);
    assert!(held(&scene, "a"));

    let mut stop_bg = base(&a, "sa", "Stop");
    stop_bg["stop_hook_active"] = json!(false);
    stop_bg["background_tasks"] = json!([{"id": "bg-1"}]);
    let out = scene.hook_raw(&stop_bg);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("先不落地"),
        "waiting for the background task stays silent: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn from_bg_turn() {}\n"),
        "background TurnEnd lands although the task is open"
    );
    assert!(held(&scene, "a"), "background hold must stay active");
    assert_idle_unconfirmed(&scene, "a");

    // Another directory lands g.txt; `c` catches up, but `a` stays untouched while held.
    scene.edit("b", "sb", "g.txt", "from b while a holds\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_for("c catches up", || {
        fs::read_to_string(scene.dir("c").join("g.txt"))
            .ok()
            .as_deref()
            == Some("from b while a holds\n")
    });
    wait_center_idle(&scene.data(), &[], WAIT_LIMIT);
    assert_eq!(
        fs::read_to_string(a.join("g.txt")).unwrap(),
        "g\n",
        "hold must keep main out of workdir while background task runs"
    );
}

/// Passing foreground check command lands immediately at `AfterTool` (without waiting
/// for TurnEnd) and produces no tool-result words on success.
#[test]
fn passing_check_lands_immediately_and_stays_silent() {
    let scene = Scene::new("check-immediate", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn checked() {}\n");
    let ver = scene.version("a");

    let reply = scene.checked_bash("a", "s1", "cargo test --workspace");
    assert!(
        Scene::said(&reply).is_empty(),
        "successful check landing must stay silent: {reply}"
    );
    assert_eq!(
        newest(&scene).expect("check must enqueue immediately").0,
        ver
    );
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn checked() {}\n")
    );
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());
}

/// Reading on after an edit, or moving to an unrelated place, says nothing
/// about the edit being finished: neither lands. The turn end lands it all.
#[test]
fn reads_and_moving_elsewhere_do_not_land_but_the_turn_end_does() {
    let scene = Scene::new("no-guessing", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn half_done() {}\n");
    for _ in 0..12 {
        assert!(Scene::said(&scene.read("a", "s1")).is_empty());
    }
    assert!(scene.queue().is_empty(), "reads must not land");

    scene.edit("a", "s1", "tools/other.rs", "fn caller() {}\n");
    scene.edit("a", "s1", "docs/new.md", "# new\n");
    assert!(scene.queue().is_empty(), "moving elsewhere must not land");

    let ver = scene.version("a");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(newest(&scene).expect("turn end must land").0, ver);
    scene.settle();
    for (file, text) in [
        ("src/lib.rs", "pub fn half_done() {}\n"),
        ("tools/other.rs", "fn caller() {}\n"),
        ("docs/new.md", "# new\n"),
    ] {
        assert_eq!(scene.on_main(file).as_deref(), Some(text));
    }
}

/// Mid-turn rejection stays silent (no todo hung, no words sent on mid-turn hooks
/// or `on-event`, visible in `aigit-agent status` and `aigit status`); once TurnEnd
/// arrives while that rejected version is still latest, it is handed over ONCE.
#[test]
fn mid_turn_rejection_silent_until_turn_end_then_delivered_once() {
    let scene = Scene::new("mid-rej-turn-end", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.pre_land("echo 'rustfmt check failed' >&2; exit 1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn bad_fmt() {}\n");

    // Check passes -> mid-turn landing enqueued and rejected.
    let chk = scene.checked_bash("a", "s1", "cargo test");
    assert!(Scene::said(&chk).is_empty(), "{chk}");
    scene.settle();
    run_plugins(&scene);

    // Non-boundary hooks (`on-event`, `read`, `prompt`) must NOT hang todo or speak.
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
    let st = scene.agent_status("a");
    assert!(
        !has_key_prefix(&st, "land-failed:"),
        "mid-turn rejection must not hang land-failed todo before boundary: {st}"
    );
    assert_eq!(
        st["rejected"]["entry"],
        scene.queue()[0]["entry"],
        "aigit-agent status must still show active rejection: {st}"
    );
    assert!(
        st["rejected"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("rustfmt check failed"),
        "{st}"
    );

    // Boundary (TurnEnd) while rejected version is still latest: delivers ONCE.
    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    assert!(
        Scene::said(&stop1).contains("rustfmt check failed"),
        "{stop1}"
    );
    // Repeated Stop must not re-deliver or re-enqueue.
    assert!(scene.stop("a", "s1", Some(0), true).is_null());
    assert_eq!(scene.queue().len(), 1, "must not re-enqueue same version");
}

/// Mid-turn rejection followed by a newer version is NEVER delivered (neither
/// mid-turn nor at TurnEnd).
#[test]
fn mid_turn_rejection_superseded_by_newer_version_is_never_sent() {
    let scene = Scene::new("mid-rej-superseded", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.pre_land(
        "cand=$(python3 -c 'import json,sys; print(json.load(sys.stdin)[\"candidate\"])')\n\
         if git show \"$cand:src/lib.rs\" | grep -q BADFMT; then \
         echo 'rustfmt failed on BADFMT' >&2; exit 1; fi",
    );
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { /* BADFMT */ }\n");

    // Check passes -> mid-turn landing rejected.
    scene.checked_bash("a", "s1", "cargo test");
    scene.settle();
    assert_eq!(scene.queue().len(), 1, "check must enqueue v1");
    assert_eq!(scene.queue()[0]["state"], "rejected");
    run_plugins(&scene);
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());

    // Edit creates newer version v2 -> no rejection delivered, status clears rejection.
    let fix = scene.edit("a", "s1", "src/lib.rs", "pub fn x() {\n    1;\n}\n");
    assert!(
        !Scene::said(&fix).contains("没能进主干"),
        "must not deliver old mid-turn rejection on edit: {fix}"
    );
    assert!(
        scene.agent_status("a")["rejected"].is_null(),
        "newer version must clear active rejection in status"
    );

    // TurnEnd lands v2 cleanly with nothing said.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() {\n    1;\n}\n")
    );
}

/// Once a version is rejected on current main, NO trigger (check, commit, or
/// TurnEnd) re-enqueues that same version while main has not moved.
#[test]
fn same_rejected_version_never_requeues_across_all_triggers() {
    let scene = Scene::new("no-requeue-all", &["a"]);
    scene.pre_land("echo 'always deny' >&2; exit 1");
    let a = scene.dir("a");
    scene.session_start("a", "s1");
    scene.prompt("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn v1() {}\n");

    // 1. External enqueue rejects v1 on M1, so EVERY hook trigger below genuinely exercises `same_rejected`.
    let enq = scene.aigit(&a, &["land", "--no-wait"]);
    assert_eq!(enq["ok"], true, "{enq}");
    scene.settle();
    assert_eq!(scene.queue().len(), 1);
    assert_eq!(scene.queue()[0]["state"], "rejected");

    // 2. Passing check on same v1, same M1 -> must NOT re-enqueue, stays silent.
    let chk = scene.checked_bash("a", "s1", "cargo check");
    assert!(
        Scene::said(&chk).is_empty(),
        "check is not a boundary: {chk}"
    );
    assert_eq!(scene.queue().len(), 1, "check must not re-enqueue v1");

    // 3. Clean commit on same tree (v1 unchanged), same M1 -> must NOT re-enqueue,
    //    AND because commit is a boundary, delivers `land-failed` ONCE on commit!
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "commit v1"]);
    let commit_reply = scene.bash("a", "s1", "git commit -m 'commit v1'");
    assert_eq!(scene.queue().len(), 1, "commit must not re-enqueue v1");
    assert!(
        Scene::said(&commit_reply).contains("always deny"),
        "commit boundary must deliver active rejection once: {commit_reply}"
    );

    // 4. TurnEnd on same v1, same M1 -> must NOT re-enqueue and must NOT repeat
    //    the rejection already delivered at the commit boundary.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(scene.queue().len(), 1, "TurnEnd must not re-enqueue v1");
}
