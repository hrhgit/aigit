//! A command left running in the background keeps main out of its work
//! directory (docs/plus/agent/README.md, "主干会并进正在干活的目录"): until
//! the main agent's turn ends with nothing left running, or the session
//! ends, or `aigit-agent.backgroundHold` runs out.

mod common;

use common::{Scene, post_tool, wait_center_idle, wait_for};
use serde_json::json;
use std::time::{Duration, Instant};

/// The agent of `dir` started `command` in the background.
fn background(scene: &Scene, dir: &str, session: &str, command: &str) {
    let input = json!({"command": command, "run_in_background": true});
    let mut payload = post_tool(&scene.dir(dir), session, "Bash", input);
    payload["tool_response"] = json!({"backgroundTaskId": "bg1"});
    scene.hook(&payload);
}

/// Whether `dir` currently has any background hold recorded in `session.holds`.
fn has_bg_hold(scene: &Scene, dir: &str) -> bool {
    scene.state(dir)["session"]["holds"]
        .as_array()
        .is_some_and(|hs| hs.iter().any(|h| h["kind"]["kind"] == "background"))
}

/// Whether the kernel currently has any active `aigit hold` on `dir`.
fn held(scene: &Scene, dir: &str) -> bool {
    scene.aigit(&scene.dir(dir), &["hold", "--list"])["held"] == true
}

/// Active kernel hold keys on `dir`.
fn hold_keys(scene: &Scene, dir: &str) -> Vec<String> {
    scene.aigit(&scene.dir(dir), &["hold", "--list"])["holds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["key"].as_str().map(str::to_string))
        .collect()
}

/// b lands a new `g.txt`; whether it then came into a. Looked at once
/// main has come into c (nobody works there) and the pass over the
/// directories is over.
fn b_lands_and_a_follows(scene: &Scene, text: &str) -> bool {
    scene.edit("b", "sb", "g.txt", text);
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    assert_eq!(scene.on_main("g.txt").unwrap(), text);
    let read = |dir: &str| std::fs::read_to_string(scene.dir(dir).join("g.txt")).ok();
    wait_for("main came into c", || read("c").as_deref() == Some(text));
    wait_center_idle(&scene.data(), &[], Duration::from_secs(30));
    read("a").as_deref() == Some(text)
}

#[test]
fn main_stays_out_while_a_background_command_runs() {
    let scene = Scene::new("bg-hold", &["a", "b", "c"]);
    scene.session_start("a", "sa");
    background(&scene, "a", "sa", "cargo bench");
    assert!(has_bg_hold(&scene, "a"));
    assert!(held(&scene, "a"), "held as soon as the hook returns");
    assert!(!b_lands_and_a_follows(&scene, "b1\n"));
    // The turn ends with the command still running: still held.
    assert!(scene.stop("a", "sa", Some(1), false).is_null());
    assert!(held(&scene, "a"));
    assert!(!b_lands_and_a_follows(&scene, "b2\n"));
    // Nothing runs any more at the next end: let go; main comes in again.
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    assert!(!has_bg_hold(&scene, "a"));
    wait_for("let go", || !held(&scene, "a"));
    assert!(b_lands_and_a_follows(&scene, "b3\n"));
}

#[test]
fn a_turn_end_that_cannot_tell_keeps_hold_and_session_end_lets_go() {
    let scene = Scene::new("bg-unsure", &["a"]);
    scene.session_start("a", "sa");
    background(&scene, "a", "sa", "sleep 100");
    assert!(held(&scene, "a"));
    // Host cannot tell (`background_tasks` omitted): confirmed bg hold stays active.
    assert!(scene.stop("a", "sa", None, false).is_null());
    assert!(held(&scene, "a"), "unsure host must keep confirmed bg hold");
    // Host confirms no background work: releases hold.
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_for("let go at settled end", || !held(&scene, "a"));
    background(&scene, "a", "sa", "sleep 100");
    assert!(held(&scene, "a"));
    // A second background command: still one holder; SessionEnd lets go.
    background(&scene, "a", "sa", "sleep 200");
    scene.session_end("a", "sa");
    wait_for("let go at the session's end", || !held(&scene, "a"));
}

#[test]
fn held_at_most_background_hold_seconds() {
    let scene = Scene::new("bg-limit", &["a"]);
    // 2s (not 1s) so crossing a Unix second boundary during startup cannot expire before `held()` runs.
    scene.config("aigit-agent.backgroundHold", "2");
    scene.session_start("a", "sa");
    let started = Instant::now();
    background(&scene, "a", "sa", "sleep 100");
    assert!(held(&scene, "a"));
    wait_for("let go after the limit", || !held(&scene, "a"));
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_foreground_command_holds_nothing() {
    let scene = Scene::new("bg-none", &["a"]);
    scene.session_start("a", "sa");
    scene.bash("a", "sa", "cargo test");
    assert!(!has_bg_hold(&scene, "a"));
    assert!(!held(&scene, "a"));
}

#[test]
fn turn_end_with_running_background_publishes_only_and_lands_on_next_turn() {
    let scene = Scene::new("bg-no-land", &["a"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 1; }\n");
    background(&scene, "a", "sa", "cargo bench");
    // Uncommitted write that only TurnEnd's publish will see.
    scene.write("a", "g.txt", "wip during bench\n");

    let mut stop_busy = common::base(&scene.dir("a"), "sa", "Stop");
    stop_busy["stop_hook_active"] = json!(false);
    stop_busy["background_tasks"] = json!([{"id": "bg1"}]);
    let out = scene.hook_raw(&stop_busy);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("后台命令还在跑，这一版先不落地"),
        "expected notice on stderr, got: {err}"
    );
    // Version was published, but nothing was landed and hold stays active.
    let v = scene.version("a");
    let shown = scene.git(&scene.repo, &["show", &format!("{v}:g.txt")]);
    assert_eq!(shown, "wip during bench");
    assert!(scene.queue().is_empty(), "{:?}", scene.queue());
    assert_eq!(scene.on_main("g.txt").unwrap(), "g\n");
    assert!(held(&scene, "a"));

    // Next turn after background command completes: lands normally and lets hold go.
    let mut stop_done = common::base(&scene.dir("a"), "sa", "Stop");
    stop_done["stop_hook_active"] = json!(false);
    stop_done["background_tasks"] = json!([]);
    let out = scene.hook_raw(&stop_done);
    assert!(out.status.success(), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("后台命令还在跑"), "{err}");
    assert_eq!(scene.on_main("g.txt").unwrap(), "wip during bench\n");
    wait_for("let go after next turn lands", || !held(&scene, "a"));
}

#[test]
fn unsure_host_uses_hold_liveness_and_hold_timeout_does_not_self_land() {
    let scene = Scene::new("bg-hold-fallback", &["a"]);
    // 2s avoids instant expiry when `background()` straddles a Unix second boundary.
    scene.config("aigit-agent.backgroundHold", "2");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 2; }\n");
    background(&scene, "a", "sa", "sleep 100");
    assert!(held(&scene, "a"));

    // Host does not report background_tasks: `hold` is alive -> notice emitted,
    // no landing, and hold stays active until it expires (2s `backgroundHold`).
    let mut stop_unknown = common::base(&scene.dir("a"), "sa", "Stop");
    stop_unknown["stop_hook_active"] = json!(false);
    let out = scene.hook_raw(&stop_unknown);
    assert!(out.status.success(), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("后台命令还在跑，这一版先不落地"), "{err}");
    assert!(scene.queue().is_empty());
    assert!(
        held(&scene, "a"),
        "unsure host must keep confirmed bg hold intact"
    );

    // Expiring after `backgroundHold` does NOT land on its own; next settled turn end lands.
    wait_for("hold expires after limit", || !held(&scene, "a"));
    assert!(scene.queue().is_empty(), "timeout must not land on its own");
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() {}\n");

    let mut stop_settled = common::base(&scene.dir("a"), "sa", "Stop");
    stop_settled["stop_hook_active"] = json!(false);
    stop_settled["background_tasks"] = json!([]);
    let out = scene.hook_raw(&stop_settled);
    assert!(out.status.success(), "{out:?}");
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("后台命令还在跑"),
        "{out:?}"
    );
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 2; }\n");
}

#[test]
fn agy_background_turn_end_skips_landing_until_fully_idle() {
    let scene = Scene::new("bg-agy", &["a"]);
    let dir = scene.dir("a");
    scene.edit("a", "conv-1", "src/lib.rs", "pub fn x() { 9; }\n");
    let stop_waiting = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-1",
        "rootConversationId": "conv-1",
        "cwd": dir,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": false,
        "error": "",
        "continuationActive": false
    });
    let out = scene.host_hook("agy", "Stop", &stop_waiting);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
        json!({})
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("后台命令还在跑，这一版先不落地"),
        "{out:?}"
    );
    assert!(scene.queue().is_empty());

    let stop_idle = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-1",
        "rootConversationId": "conv-1",
        "cwd": dir,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    let out = scene.host_hook("agy", "Stop", &stop_idle);
    assert!(out.status.success(), "{out:?}");
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("后台命令还在跑"),
        "{out:?}"
    );
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 9; }\n");
}

/// Followups #15 & foreground tool hold:
/// - Single-file `Edit` / `Read` `PreToolUse` short-circuits with zero hold and no state file.
/// - Foreground `Bash` `PreToolUse` acquires a per-call foreground hold (`aigit-agent-tool-...`)
///   so catch-up merges stay out while the command runs, and `PostToolUse` releases it.
/// - Declared background `PreToolUse` acquires the background hold (`aigit-agent`) immediately.
#[test]
fn pre_tool_use_with_run_in_background_acquires_hold_before_command_runs() {
    let scene = Scene::new("bg-pre-tool", &["a", "b", "c"]);

    // Ordinary single-file PreToolUse (Edit) must not acquire hold or touch state.
    assert!(scene.pre_edit("a", "sa", "f.txt").is_null());
    assert!(!held(&scene, "a"));
    assert!(!scene.state_file("a").exists());

    // Foreground Bash PreToolUse acquires a foreground tool hold and blocks catch-up until PostToolUse.
    let mut pre_fg = common::base(&scene.dir("a"), "sa", "PreToolUse");
    pre_fg["tool_name"] = json!("Bash");
    pre_fg["tool_use_id"] = json!("call-fg-1");
    pre_fg["tool_input"] = json!({"command": "cargo test", "run_in_background": false});
    assert!(scene.hook(&pre_fg).is_null());
    assert!(!has_bg_hold(&scene, "a"));
    assert!(
        hold_keys(&scene, "a")
            .iter()
            .any(|k| k.starts_with("aigit-agent-tool-")),
        "foreground Bash PreToolUse must acquire a foreground tool hold: {:?}",
        hold_keys(&scene, "a")
    );
    assert!(!b_lands_and_a_follows(&scene, "from b during fg bash\n"));

    let mut post_fg = post_tool(
        &scene.dir("a"),
        "sa",
        "Bash",
        json!({"command": "cargo test", "run_in_background": false}),
    );
    post_fg["tool_use_id"] = json!("call-fg-1");
    assert!(scene.hook(&post_fg).is_null());
    assert!(
        !held(&scene, "a"),
        "PostToolUse must release foreground hold"
    );

    // Declared background PreToolUse acquires background hold (`aigit-agent-bg`), before PostToolUse ever runs.
    let mut pre_bg = common::base(&scene.dir("a"), "sa", "PreToolUse");
    pre_bg["tool_name"] = json!("Bash");
    pre_bg["tool_input"] = json!({"command": "cargo test", "run_in_background": true});
    assert!(scene.hook(&pre_bg).is_null());
    assert!(has_bg_hold(&scene, "a"));
    assert!(
        hold_keys(&scene, "a").iter().any(|k| k == "aigit-agent-bg"),
        "background PreToolUse must hold aigit-agent-bg: {:?}",
        hold_keys(&scene, "a")
    );

    // Another dir landing while the command is still starting/running must stay out of `a`.
    assert!(!b_lands_and_a_follows(
        &scene,
        "from b during pre-tool bg\n"
    ));

    // Settled turn end releases hold and lets main merge in again.
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_for("let go after settled stop", || !held(&scene, "a"));
    assert!(b_lands_and_a_follows(&scene, "from b after bg done\n"));
}

#[test]
fn foreground_tool_hold_parallel_promotion_denial_and_disable() {
    let scene = Scene::new("fg-hold-edges", &["a"]);
    scene.session_start("a", "sa");

    // 1. Two parallel foreground Bash calls hold distinct keys; finishing one keeps the other held.
    for id in ["t1", "t2"] {
        let mut pre = common::base(&scene.dir("a"), "sa", "PreToolUse");
        pre["tool_name"] = json!("Bash");
        pre["tool_use_id"] = json!(id);
        pre["tool_input"] = json!({"command": "sleep 1"});
        assert!(scene.hook(&pre).is_null());
    }
    assert_eq!(
        hold_keys(&scene, "a").len(),
        2,
        "{:?}",
        hold_keys(&scene, "a")
    );

    let mut post1 = post_tool(&scene.dir("a"), "sa", "Bash", json!({"command": "sleep 1"}));
    post1["tool_use_id"] = json!("t1");
    assert!(scene.hook(&post1).is_null());
    assert_eq!(
        hold_keys(&scene, "a").len(),
        1,
        "releasing t1 must keep t2 held: {:?}",
        hold_keys(&scene, "a")
    );

    // 2. t2 auto-promotes to background in PostToolUse: switches to `aigit-agent-bg` cleanly.
    let mut post2 = post_tool(&scene.dir("a"), "sa", "Bash", json!({"command": "sleep 1"}));
    post2["tool_use_id"] = json!("t2");
    post2["tool_response"] = json!({"backgroundTaskId": "bg-promoted"});
    assert!(scene.hook(&post2).is_null());
    assert_eq!(hold_keys(&scene, "a"), vec!["aigit-agent-bg"]);

    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    assert!(!held(&scene, "a"));

    // 3. Permission-denied PreToolUse (no PostToolUse) is cleaned up on next TurnStart.
    let mut denied = common::base(&scene.dir("a"), "sa", "PreToolUse");
    denied["tool_name"] = json!("Bash");
    denied["tool_use_id"] = json!("t-denied");
    denied["tool_input"] = json!({"command": "rm -rf /tmp/x"});
    assert!(scene.hook(&denied).is_null());
    assert!(held(&scene, "a"));
    scene.prompt("a", "sa");
    assert!(
        !held(&scene, "a"),
        "TurnStart must drain leftover foreground hold"
    );

    // 4. `foregroundHold = 0` disables foreground holds completely.
    scene.config("aigit-agent.foregroundHold", "0");
    let mut disabled = common::base(&scene.dir("a"), "sa", "PreToolUse");
    disabled["tool_name"] = json!("Bash");
    disabled["tool_use_id"] = json!("t-disabled");
    disabled["tool_input"] = json!({"command": "cargo test"});
    assert!(scene.hook(&disabled).is_null());
    assert!(!held(&scene, "a"), "foregroundHold=0 must hold nothing");
}

/// Agentfix3 regression (followups #15 on agy): when a foreground `run_command`
/// (`cargo test`) auto-backgrounds in agy without firing `PostToolUse`, agy
/// emits `Stop(fullyIdle: false)` while waiting. That `Stop` must acquire
/// `hold` so other dirs' landings cannot merge into `a` mid-test and corrupt
/// in-flight compilation / doctest consistency.
#[test]
fn agy_stop_with_fully_idle_false_acquires_hold_to_block_catch_up() {
    let scene = Scene::new("bg-agy-hold", &["a", "b", "c"]);
    let dir_a = scene.dir("a");
    scene.edit("a", "conv-bg", "src/lib.rs", "pub fn x() { 10; }\n");

    let stop_waiting = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-bg",
        "rootConversationId": "conv-bg",
        "cwd": dir_a,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": false,
        "error": "",
        "continuationActive": false
    });
    let out = scene.host_hook("agy", "Stop", &stop_waiting);
    assert!(out.status.success(), "{out:?}");
    assert!(
        held(&scene, "a"),
        "agy Stop(fullyIdle: false) must hold aigit-agent kernel hold while background work runs"
    );
    assert!(
        !b_lands_and_a_follows(&scene, "from b while agy cargo test runs\n"),
        "main must stay out of a while agy waits on background cargo test"
    );

    // Once background command finishes, agy sends Stop(fullyIdle: true):
    // lands a's version and releases hold.
    let stop_idle = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-bg",
        "rootConversationId": "conv-bg",
        "cwd": dir_a,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    let out = scene.host_hook("agy", "Stop", &stop_idle);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 10; }\n");
    wait_for("agy hold released", || !held(&scene, "a"));
    assert!(b_lands_and_a_follows(&scene, "from b after agy finished\n"));
}
