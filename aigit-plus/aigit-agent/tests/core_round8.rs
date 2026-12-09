//! Round 8 (`agentfix8`) integration tests: sidecar `writers`, `corrupt_state`
//! alarm, symlink `Place::locate` normalization (L-06), plugin interface
//! migrations, host bridging fixes, and foreground tool holds.

mod common;

use common::Scene;
use serde_json::{Value, json};
use std::fs;
use std::process::Command;

#[test]
fn writers_sidecar_migration_and_corrupt_state_alarm() {
    let scene = Scene::new("writers-sidecar-corrupt", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "edited by main\n");

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    assert!(
        sidecar_path.is_file(),
        "expected sidecar at {sidecar_path:?}"
    );
    let raw_state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert!(
        raw_state["session"].get("writers").is_none(),
        "state JSON must not inline writers: {raw_state}"
    );

    // Legacy migration: inject inline writers into <key>.json and delete sidecar,
    // then run `lock_light` (as `on-event` does) + save and verify writers survive.
    fs::remove_file(&sidecar_path).unwrap();
    let mut legacy = raw_state;
    legacy["session"]["writers"] = json!({"f.txt": "sub-1"});
    fs::write(&state_path, serde_json::to_vec(&legacy).unwrap()).unwrap();

    let dir_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    {
        let mut locked = aigit_agent::core::state::lock_light(&scene.data(), &dir_a).unwrap();
        locked.save(true).unwrap();
    }
    let migrated_state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert!(migrated_state["session"].get("writers").is_none());
    assert!(sidecar_path.is_file());
    let reloaded = aigit_agent::core::state::lock(&scene.data(), &dir_a).unwrap();
    assert_eq!(
        reloaded
            .state
            .session
            .writers
            .get("f.txt")
            .map(String::as_str),
        Some("sub-1"),
        "legacy inline writers must migrate losslessly into <key>.seen.json"
    );
    drop(reloaded);

    // L-11(2): corrupt state JSON surfaces a `corrupt_state` alarm in `aigit agent status`.
    let corrupt_file = scene.data().join("agent/dirs/deadbeef00000000.json");
    fs::write(&corrupt_file, b"{corrupt json").unwrap();
    let st = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "corrupt_state"),
        "corrupt state file must surface corrupt_state alarm: {st}"
    );
}

#[cfg(unix)]
#[test]
fn l06_ask_git_symlink_normalizes_to_same_state_key() {
    use std::io::Write;
    use std::os::unix::fs::symlink;

    let scene = Scene::new("l06-symlink-key", &["a"]);
    let real_a = scene.dir("a");
    let link_a = scene.root.join("a-link");
    symlink(&real_a, &link_a).unwrap();

    let payload = json!({
        "hook_event_name": "SessionStart",
        "session_id": "s1",
        "cwd": link_a,
    });
    for force_ask_git in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
        cmd.args(["hook", "claude", "SessionStart"]);
        scene.env(&mut cmd);
        if force_ask_git {
            cmd.env("GIT_CONFIG_COUNT", "0");
        }
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let state_files: Vec<_> = fs::read_dir(scene.data().join("agent/dirs"))
        .unwrap()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.ends_with(".json") && !n.ends_with(".seen.json")
        })
        .collect();
    assert_eq!(
        state_files.len(),
        1,
        "Found::Here and Found::AskGit must map symlinked worktree to the same state file: {state_files:?}"
    );
}

#[test]
fn m05_codex_and_agy_background_pre_tool_and_failed_post_tool() {
    // 1. Codex PreToolUse with `"background": true` must NOT be dropped by byte fast-path.
    let scene = Scene::new("m05-pre-bg", &["a"]);
    let pre_codex = json!({
        "hook_event_name": "PreToolUse",
        "session_id": "s-codex",
        "cwd": scene.dir("a"),
        "tool_name": "custom_runner",
        "tool_input": {"background": true},
    });
    let out = scene.host_hook("codex", "PreToolUse", &pre_codex);
    assert!(out.status.success(), "{out:?}");
    assert!(
        scene.state("a")["session"]["background"]["since"].is_u64(),
        "Codex PreToolUse with background:true must record background lease: {}",
        scene.state("a")
    );

    // 2. agy PreToolUse with `run_workflow` must record background lease.
    let scene2 = Scene::new("m05-agy-wf", &["a"]);
    let pre_agy = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "c1",
        "rootConversationId": "c1",
        "cwd": scene2.dir("a"),
        "toolCall": {"name": "run_workflow", "id": "wf1", "args": {"Description": "fan out"}}
    });
    let out2 = scene2.host_hook("agy", "PreToolUse", &pre_agy);
    assert!(out2.status.success(), "{out2:?}");
    assert!(
        scene2.state("a")["session"]["background"]["since"].is_u64(),
        "agy PreToolUse run_workflow must record background lease: {}",
        scene2.state("a")
    );

    // 3. Codex & agy AfterTool failed background tool must NOT report `background = true`.
    let codex = aigit_agent::hosts::by_name("codex").unwrap();
    let failed_codex = codex
        .parse(
            Some("PostToolUse"),
            &json!({
                "hook_event_name": "PostToolUse",
                "session_id": "s1",
                "cwd": "/tmp",
                "tool_name": "Bash",
                "tool_input": {"command": "sleep 10", "background": true},
                "tool_response": {"exit_code": 1, "is_error": true}
            }),
        )
        .unwrap()
        .unwrap();
    let tool = failed_codex.tool.unwrap();
    assert!(
        !tool.background,
        "failed Codex background tool must not stay background"
    );
    assert_eq!(tool.ok, Some(false));

    let agy = aigit_agent::hosts::by_name("agy").unwrap();
    let failed_agy = agy
        .parse(
            Some("PostToolUse"),
            &json!({
                "hookEventName": "PostToolUse",
                "conversationId": "c1",
                "rootConversationId": "c1",
                "cwd": "/tmp",
                "toolCall": {"name": "invoke_subagent", "args": {"TypeName": "research"}},
                "error": "quota exceeded"
            }),
        )
        .unwrap()
        .unwrap();
    let tool = failed_agy.tool.unwrap();
    assert!(
        !tool.background,
        "failed agy background tool must not stay background"
    );
    assert_eq!(tool.ok, Some(false));
}

#[test]
fn m15_late_turn_end_after_session_end_does_not_resurrect_session() {
    let scene = Scene::new("m15-resurrect", &["a"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "unlanded work\n");
    scene.session_end("a", "sa");
    assert!(scene.state("a")["session"]["ended"].is_u64());

    // Racing TurnEnd arrives for the same already-ended session `sa`.
    assert!(scene.stop("a", "sa", None, false).is_null());
    let st = scene.state("a");
    assert!(
        st["session"]["ended"].is_u64(),
        "late TurnEnd must not clear session.ended: {st}"
    );
    assert!(
        st["session"]["idle"].is_null(),
        "late TurnEnd must not mark ended session idle: {st}"
    );
    let status = scene.agent_status("a");
    assert!(
        status["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "session_ended"),
        "session_ended alarm must stay raised: {status}"
    );
}

#[test]
fn l10_codex_short_turn_idle_with_unlanded_work_raises_unlanded_alarm() {
    let scene = Scene::new("l10-unlanded", &["a"]);
    scene.config("aigit-agent.alarmAfter", "0");
    let dir_a = scene.dir("a");

    // Codex edits a file and stops without background inventory (`settled: None`).
    let edit_path = scene.write("a", "f.txt", "codex short edit\n");
    let post = json!({
        "hook_event_name": "PostToolUse",
        "session_id": "codex-1",
        "cwd": dir_a,
        "tool_name": "Edit",
        "tool_input": {"file_path": edit_path},
        "tool_response": {"ok": true}
    });
    assert!(
        scene
            .host_hook("codex", "PostToolUse", &post)
            .status
            .success()
    );

    let stop = json!({
        "hook_event_name": "Stop",
        "session_id": "codex-1",
        "cwd": dir_a,
        "stop_hook_active": false
    });
    assert!(scene.host_hook("codex", "Stop", &stop).status.success());

    let st = scene.agent_status("a");
    assert!(
        st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "unlanded"),
        "long-idle workdir with unlanded changes must surface unlanded alarm: {st}"
    );
}

#[cfg(unix)]
#[test]
fn rejected_detail_paths_narrow_land_failed_while_keeping_full_batch() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("detail-paths", &["a"]);
    let hook = scene.data().join("hooks/pre-land");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(
        &hook,
        "#!/bin/sh\necho '{\"decision\":\"deny\",\"reason\":\"b.txt needs fix\",\"paths\":[\"g.txt\"]}'\n",
    )
    .unwrap();
    let mut perms = fs::metadata(&hook).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&hook, perms).unwrap();

    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "good change\n");
    scene.edit("a", "sa", "g.txt", "bad change\n");

    // Moving to a new place (Code `src/other.rs`) triggers Signal 4 mid-turn landing,
    // which pre-land rejects blaming only `g.txt`.
    scene.edit("a", "sa", "src/other.rs", "pub fn ok() {}\n");
    scene.settle();

    // Editing `f.txt` (not blamed in detail.paths) stays quiet; editing `g.txt` delivers `land-failed`.
    let on_f = Scene::said(&scene.edit("a", "sa", "f.txt", "good change 2\n"));
    assert!(
        !on_f.contains("b.txt needs fix"),
        "unblamed f.txt must stay quiet: {on_f:?}"
    );
    let on_g = Scene::said(&scene.edit("a", "sa", "g.txt", "fixed g\n"));
    assert!(
        on_g.contains("b.txt needs fix"),
        "blamed g.txt must deliver land-failed: {on_g:?}"
    );
    // Batch must still keep `f.txt` from the rejected request.
    let batch = scene.state("a")["landing"]["batch"].clone();
    assert!(
        batch.as_array().unwrap().iter().any(|p| p == "f.txt"),
        "full rejected batch must still be restored: {batch}"
    );
}
