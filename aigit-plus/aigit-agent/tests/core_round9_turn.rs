//! Round 9 (`agentfix9`) turn-end, subagent isolation, and hot-path regression tests:
//! S-05 (shared-dir subagent bg lifecycle + sibling standalone isolation),
//! S-11 (dsh standalone subagent/end with bg lease),
//! S-12 (stale Stop wait_for_landing preserves LAND_ENV),
//! M-06 (Codex denied fg hold reclaim + Interrupt drains subagent fg),
//! M-24 / L-12 (light lock skips sidecar, agy hooks.json matcher & big Write fast-path).

mod common;

use common::{Scene, base, post_tool};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::Duration;

fn held(scene: &Scene, dir: &str) -> bool {
    scene.aigit(&scene.dir(dir), &["hold", "--list"])["held"] == true
}

fn hold_keys(scene: &Scene, dir: &str) -> Vec<String> {
    scene.aigit(&scene.dir(dir), &["hold", "--list"])["holds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["key"].as_str().map(str::to_string))
        .collect()
}

/// S-05(1)(2): shared-dir subagent bg hold is released on `SubagentStop` instead of
/// staying stuck until main Stop, and agy subagent `Stop(fullyIdle: false)` upgrades
/// hold to a per-agent bg hold instead of dropping protection.
#[test]
fn s05_shared_dir_subagent_bg_lifecycle() {
    let scene = Scene::new("s05-sub-bg", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    let mut sub_bg = post_tool(
        &dir_a,
        "s1",
        "Bash",
        json!({"command": "sleep 10", "run_in_background": true}),
    );
    sub_bg["agent_id"] = json!("sub-1");
    sub_bg["agent_type"] = json!("worker");
    sub_bg["tool_response"] = json!({"backgroundTaskId": "bg-sub"});
    scene.hook(&sub_bg);
    assert!(held(&scene, "a"));

    let mut sub_stop = base(&dir_a, "s1", "SubagentStop");
    sub_stop["agent_id"] = json!("sub-1");
    sub_stop["agent_type"] = json!("worker");
    sub_stop["stop_hook_active"] = json!(false);
    sub_stop["background_tasks"] = json!([]);
    scene.hook(&sub_stop);
    assert!(
        !held(&scene, "a"),
        "S-05(1): shared-dir subagent SubagentStop must release its own bg hold: {:?}",
        hold_keys(&scene, "a")
    );

    let pre_agy_sub = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "sub-agy",
        "rootConversationId": "s1",
        "cwd": dir_a,
        "toolCall": {"id": "c-sub", "name": "run_command", "args": {"CommandLine": "cargo test"}}
    });
    assert!(
        scene
            .host_hook("agy", "PreToolUse", &pre_agy_sub)
            .status
            .success()
    );
    assert!(held(&scene, "a"));
    let stop_agy_sub = json!({
        "hookEventName": "Stop",
        "conversationId": "sub-agy",
        "rootConversationId": "s1",
        "cwd": dir_a,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": false,
        "error": "",
        "continuationActive": false
    });
    assert!(
        scene
            .host_hook("agy", "Stop", &stop_agy_sub)
            .status
            .success()
    );
    assert!(
        held(&scene, "a"),
        "S-05(2): agy shared-dir subagent Stop(fullyIdle:false) must keep bg hold: {:?}",
        hold_keys(&scene, "a")
    );
}

/// S-05(3): two sibling standalone subagents in a worktree without a main session
/// do not release each other's holds or land half-done WIP when the first finishes.
#[test]
fn s05_sibling_standalone_subagent_isolation() {
    let scene = Scene::new("s05-siblings", &["w"]);
    let dir_w = scene.dir("w");
    let pre_b = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "worker-B",
        "rootConversationId": "coord",
        "cwd": dir_w,
        "toolCall": {"id": "cb1", "name": "run_command", "args": {"CommandLine": "cargo test"}}
    });
    assert!(
        scene
            .host_hook("agy", "PreToolUse", &pre_b)
            .status
            .success()
    );
    scene.write("w", "g.txt", "worker B half-done WIP\n");
    let edit_b = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "worker-B",
        "rootConversationId": "coord",
        "cwd": dir_w,
        "error": "",
        "result": "ok",
        "toolCall": {"id": "cb2", "name": "write_file", "args": {"Path": dir_w.join("g.txt")}}
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &edit_b)
            .status
            .success()
    );
    let stop_a = json!({
        "hookEventName": "Stop",
        "conversationId": "worker-A",
        "rootConversationId": "coord",
        "cwd": dir_w,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    assert!(scene.host_hook("agy", "Stop", &stop_a).status.success());
    assert!(
        held(&scene, "w"),
        "S-05(3): worker-A ending must not clear worker-B's active hold"
    );
    assert_eq!(
        scene.on_main("g.txt").as_deref(),
        Some("g\n"),
        "S-05(3): worker-A ending must not land worker-B's half-done WIP"
    );
}

/// M-06: (1) on Codex (no `BeforeModel`), a permission-denied `PreToolUse(Bash)`
/// hold is reclaimed when a subsequent unrelated tool completes; (2) `Interrupt` /
/// `StopFailure` also drains leftover subagent foreground holds.
#[test]
fn m06_codex_denied_fg_hold_reclaimed_and_failed_turn_end_drains_subagent_fg() {
    let scene = Scene::new("m06-codex-fg", &["a"]);
    let dir_a = scene.dir("a");

    let pre = json!({
        "hook_event_name": "PreToolUse",
        "session_id": "sc",
        "cwd": dir_a,
        "tool_name": "Bash",
        "tool_use_id": "t1",
        "tool_input": {"command": "rm -rf /tmp/x"}
    });
    assert!(
        scene
            .host_hook("codex", "PreToolUse", &pre)
            .status
            .success()
    );
    assert!(held(&scene, "a"));

    let next_read = json!({
        "hook_event_name": "PostToolUse",
        "session_id": "sc",
        "cwd": dir_a,
        "tool_name": "read_file",
        "tool_use_id": "t2",
        "tool_input": {"file_path": dir_a.join("f.txt")},
        "tool_response": {"ok": true}
    });
    assert!(
        scene
            .host_hook("codex", "PostToolUse", &next_read)
            .status
            .success()
    );
    assert!(
        !held(&scene, "a"),
        "M-06(1): denied Codex PreToolUse fg hold must be reclaimed on subsequent tool: {:?}",
        hold_keys(&scene, "a")
    );

    let mut sub_pre = base(&dir_a, "sc", "PreToolUse");
    sub_pre["agent_id"] = json!("sub-m06");
    sub_pre["tool_name"] = json!("Bash");
    sub_pre["tool_use_id"] = json!("tsub");
    sub_pre["tool_input"] = json!({"command": "cargo test"});
    scene.hook(&sub_pre);
    assert!(held(&scene, "a"));

    let interrupt = json!({
        "hook_event_name": "Interrupt",
        "session_id": "sc",
        "cwd": dir_a
    });
    assert!(
        scene
            .host_hook("codex", "Interrupt", &interrupt)
            .status
            .success()
    );
    assert!(
        !held(&scene, "a"),
        "M-06(2): Interrupt must drain leftover subagent foreground holds: {:?}",
        hold_keys(&scene, "a")
    );
}

/// S-11: a standalone worktree `dsh` subagent that once held a background lease
/// and terminates via `subagent/end` with `active_jobs: null, active_subagents: null`
/// must land its changes, release its hold, and mark `session_ended`.
#[test]
fn s11_dsh_standalone_subagent_end_with_bg_lease_lands_and_marks_ended() {
    let scene = Scene::new("s11-dsh-sub-end", &["d"]);
    let dir_d = scene.dir("d");

    let bg_after = json!({
        "hook": "after-tool",
        "dsh_event": "tools/post-execute",
        "session_id": "dsh-sub-bg",
        "cwd": dir_d,
        "subagent": {"id": "dsh-sub-bg", "kind": "worker", "parent_is_root": true},
        "tool_name": "bash",
        "tool_input": {"command": "sleep 30", "run_in_background": true},
        "tool_result": {"is_error": false, "value": {"kind": "background", "jobId": "j1"}}
    });
    assert!(
        scene
            .host_hook("dsh", "after-tool", &bg_after)
            .status
            .success()
    );
    assert!(held(&scene, "d"));

    scene.write("d", "src/lib.rs", "pub fn from_dsh_s11() {}\n");
    let edit_after = json!({
        "hook": "after-tool",
        "dsh_event": "tools/post-execute",
        "session_id": "dsh-sub-bg",
        "cwd": dir_d,
        "subagent": {"id": "dsh-sub-bg", "kind": "worker", "parent_is_root": true},
        "tool_name": "edit",
        "tool_input": {"file_path": dir_d.join("src/lib.rs")},
        "tool_result": {"is_error": false}
    });
    assert!(
        scene
            .host_hook("dsh", "after-tool", &edit_after)
            .status
            .success()
    );

    let sub_end = json!({
        "hook": "turn-end",
        "dsh_event": "subagent/end",
        "session_id": "dsh-sub-bg",
        "cwd": dir_d,
        "origin": "subagent",
        "subagent": {"id": "dsh-sub-bg", "kind": "worker", "parent_is_root": true},
        "stop_reason": "completed",
        "active_jobs": null,
        "active_subagents": null,
        "continued": false
    });
    let out = scene.host_hook("dsh", "turn-end", &sub_end);
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("后台命令还在跑"),
        "S-11: terminated dsh subagent/end must not defer landing as bg running: {stderr}"
    );
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn from_dsh_s11() {}\n"),
        "S-11: terminated dsh subagent/end must land work"
    );
    assert!(!held(&scene, "d"), "S-11: hold must be released");
    assert!(
        scene.agent_status("d")["session_ended"].is_u64(),
        "S-11: session_ended must be recorded: {}",
        scene.agent_status("d")
    );
}

/// S-12: when `Stop` is waiting on a slow `pre-land` hook that fails with an
/// environment fault, and a new session `s2` starts during the wait, the stale
/// `s1` `Stop` must check `turn_is_fresh` BEFORE consuming results so it does
/// not swallow `LAND_ENV` away from `s2`.
#[cfg(unix)]
#[test]
fn s12_stale_stop_wait_for_landing_preserves_land_env_for_new_session() {
    let scene = Scene::new("s12-stale-land-env", &["a"]);
    scene.config("aigit-agent.turnEndWait", "5");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "needs land\n");

    scene.pre_land(
        "sleep 1.2\necho '{\"decision\":\"deny\",\"reason\":\"hook 无法启动：missing tool\",\"infra\":true}'\n",
    );

    let stop_s1 = json!({
        "hook_event_name": "Stop",
        "session_id": "s1",
        "cwd": scene.dir("a"),
        "stop_hook_active": false,
        "background_tasks": [],
    });
    let scene_ref = &scene;
    let out = std::thread::scope(|scope| {
        let stop_thread = scope.spawn(|| scene_ref.hook_raw(&stop_s1));
        std::thread::sleep(Duration::from_millis(400));
        scene_ref.session_start("a", "s2");
        stop_thread.join().unwrap()
    });
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("落地因环境故障被退回"),
        "S-12: stale s1 Stop must not print turn-end env_fault notice to dead stderr: {stderr}"
    );
    let status = scene.agent_status("a");
    let has_land_env_word = status["held"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|w| w["key"] == "land-env");
    assert!(
        has_land_env_word,
        "S-12: stale s1 Stop must preserve LAND_ENV note for active s2: {status}"
    );
}

/// M-24 & L-12:
/// (1) `PreToolUse(Bash)`, `PostToolBatch`, `PostToolUse(Grep)` do not touch `.seen.json`;
/// (2) `hosts/agy/hooks.json` `PreToolUse` narrows `matcher` away from `"*"`;
/// (3) 200 KB `PreToolUse(Write)` whose content contains `"Bash"` short-circuits cleanly.
#[test]
fn m24_l12_light_lock_skips_sidecar_and_big_write_literal_short_circuits() {
    let scene = Scene::new("m24-l12", &["a"]);
    let dir_a = scene.dir("a");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "v1\n");

    let sidecar = scene.state_file("a").with_extension("seen.json");
    assert!(sidecar.is_file());
    fs::remove_file(&sidecar).unwrap();
    fs::create_dir_all(&sidecar).unwrap();

    let mut pre_bash = base(&dir_a, "s1", "PreToolUse");
    pre_bash["tool_name"] = json!("Bash");
    pre_bash["tool_use_id"] = json!("t-light");
    pre_bash["tool_input"] = json!({"command": "ls"});
    let out = scene.hook_raw(&pre_bash);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).trim().is_empty(),
        "M-24: PreToolUse(Bash) must not read sidecar: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(held(&scene, "a"), "M-24: PreToolUse(Bash) must still hold");

    let batch = base(&dir_a, "s1", "PostToolBatch");
    let out_batch = scene.hook_raw(&batch);
    assert!(out_batch.status.success(), "{out_batch:?}");
    assert!(
        String::from_utf8_lossy(&out_batch.stderr).trim().is_empty(),
        "M-24: PostToolBatch must not read sidecar: {}",
        String::from_utf8_lossy(&out_batch.stderr)
    );
    assert!(!held(&scene, "a"), "PostToolBatch must drain fg hold");

    let mut grep = post_tool(&dir_a, "s1", "Grep", json!({"pattern": "foo"}));
    grep["tool_use_id"] = json!("t-grep");
    let out_grep = scene.hook_raw(&grep);
    assert!(out_grep.status.success(), "{out_grep:?}");
    assert!(
        String::from_utf8_lossy(&out_grep.stderr).trim().is_empty(),
        "M-24: PostToolUse(Grep) must not read sidecar: {}",
        String::from_utf8_lossy(&out_grep.stderr)
    );
    fs::remove_dir_all(&sidecar).unwrap();

    let hooks_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("hosts/agy/hooks.json");
    let hooks_json: Value =
        serde_json::from_str(&fs::read_to_string(&hooks_path).unwrap()).unwrap();
    let matcher = hooks_json["aigit"]["PreToolUse"][0]["matcher"]
        .as_str()
        .unwrap();
    assert_ne!(
        matcher, "*",
        "L-12: agy PreToolUse matcher must be narrowed"
    );
    for tool in [
        "run_command",
        "schedule",
        "invoke_subagent",
        "run_workflow",
        "swarm",
        "multi_edit_file",
        "multi_replace_file_content",
    ] {
        assert!(
            matcher.split('|').any(|m| m == tool),
            "L-12: agy PreToolUse matcher missing {tool}: {matcher}"
        );
    }

    let big_content = format!(
        "{} \"Bash\" \"run_in_background\": true {}",
        "x".repeat(100_000),
        "y".repeat(100_000)
    );
    let mut big_write = base(&dir_a, "s1", "PreToolUse");
    big_write["tool_name"] = json!("Write");
    big_write["tool_use_id"] = json!("t-big");
    big_write["tool_input"] = json!({"file_path": dir_a.join("f.txt"), "content": big_content});
    let out_big = scene.hook_raw(&big_write);
    assert!(out_big.status.success(), "{out_big:?}");
    assert!(
        !held(&scene, "a"),
        "L-12: big Write with literal Bash in content must not acquire hold"
    );
}
