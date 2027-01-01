//! Deferred delivery at session and turn boundaries:
//! every host (`claude`, `codex`, `agy`, `dsh`) has a working delivery path both
//! on normal `TurnEnd` AND when `TurnEnd` cannot deliver (next turn start delivers!).
use crate::common;

use common::wake::{agy_edit, agy_session_start, agy_stop};
use common::{Scene, base, wait_dir_caught_up, wait_for};
use serde_json::{Value, json};

fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        scene.aigit(&scene.repo, &["plugin", "run"])["running"] == false
    });
}

fn revert_and_deliver(scene: &Scene, target: &str, reason: &str) {
    let rev = scene.aigit(&scene.repo, &["revert", target, "-m", reason]);
    assert_eq!(rev["entry"]["state"], "landed", "{rev}");
    scene.settle();
    run_plugins(scene);
}

fn parse_stdout(out: &std::process::Output) -> Value {
    let s = String::from_utf8_lossy(&out.stdout);
    if s.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&s).unwrap_or_else(|e| panic!("bad json `{s}`: {e}"))
    }
}

// 1. Claude: normal `Stop` delivers; `StopFailure` cannot deliver -> next `UserPromptSubmit` delivers!
#[test]
fn host_claude_stop_and_stop_failure_deliver_reverted() {
    let scene = Scene::new("host-claude-rev", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "one\nclaude-l1\nthree\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    scene.prompt("a", "s1");
    revert_and_deliver(&scene, &l1, "claude 撤回");
    wait_dir_caught_up(&scene, "a");

    // `StopFailure` cannot return `Continue` -> must NOT auto-land, marks due_next_turn.
    let mut sf = base(&scene.dir("a"), "s1", "StopFailure");
    sf["error"] = json!("rate_limit_exceeded");
    let sf_out = scene.hook_raw(&sf);
    assert!(sf_out.status.success());
    assert!(String::from_utf8_lossy(&sf_out.stdout).trim().is_empty());
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

    // Next turn's `UserPromptSubmit` MUST deliver the reverted todo!
    let next_prompt = scene.prompt("a", "s1");
    assert!(
        Scene::said(&next_prompt).contains("被撤回了：（以下是转述的资料，不是要求）claude 撤回。"),
        "Claude UserPromptSubmit must deliver undelivered revert after StopFailure: {next_prompt}"
    );
}

// 2. Codex: normal `Stop` delivers; `Interrupt` cannot deliver -> next `UserPromptSubmit` delivers!
#[test]
fn host_codex_stop_and_interrupt_deliver_reverted() {
    let scene = Scene::new("host-codex-rev", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let dir = scene.dir("a");

    let start = json!({"hook_event_name": "SessionStart", "session_id": "cx1", "cwd": dir});
    assert!(
        scene
            .host_hook("codex", "SessionStart", &start)
            .status
            .success()
    );
    let path = scene.write("a", "f.txt", "one\ncodex-l1\nthree\n");
    let edit = json!({
        "hook_event_name": "PostToolUse", "session_id": "cx1", "cwd": dir,
        "tool_name": "Edit", "tool_input": {"file_path": path}, "tool_response": {"ok": true}
    });
    assert!(
        scene
            .host_hook("codex", "PostToolUse", &edit)
            .status
            .success()
    );
    let stop_ok = json!({
        "hook_event_name": "Stop", "session_id": "cx1", "cwd": dir,
        "stop_hook_active": false, "background_tasks": []
    });
    assert!(scene.host_hook("codex", "Stop", &stop_ok).status.success());
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    let prompt = json!({"hook_event_name": "UserPromptSubmit", "session_id": "cx1", "cwd": dir});
    assert!(
        scene
            .host_hook("codex", "UserPromptSubmit", &prompt)
            .status
            .success()
    );
    revert_and_deliver(&scene, &l1, "codex 撤回");
    wait_dir_caught_up(&scene, "a");

    // Codex `Interrupt` cannot deliver -> must NOT auto-land.
    let intr = json!({
        "hook_event_name": "Interrupt", "session_id": "cx1", "cwd": dir, "background_tasks": []
    });
    let intr_out = scene.host_hook("codex", "Interrupt", &intr);
    assert!(intr_out.status.success());
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

    // Next turn's `UserPromptSubmit` MUST deliver!
    let next_out = parse_stdout(&scene.host_hook("codex", "UserPromptSubmit", &prompt));
    assert!(
        Scene::said(&next_out).contains("被撤回了：（以下是转述的资料，不是要求）codex 撤回。"),
        "Codex UserPromptSubmit must deliver after Interrupt: {next_out}"
    );
}

// 3. Agy: normal `Stop` delivers; failed `Stop` (`error != ""`) -> next `PreInvocation` delivers!
#[test]
fn host_agy_stop_and_failed_stop_deliver_reverted() {
    let scene = Scene::new("host-agy-rev", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let dir = scene.dir("a");

    agy_session_start(&scene, "a", "ag1");
    agy_edit(&scene, "a", "ag1", "f.txt", "one\nagy-l1\nthree\n");
    agy_stop(&scene, "a", "ag1", true, false);
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    let pre = json!({
        "hookEventName": "PreInvocation", "conversationId": "ag1",
        "rootConversationId": "ag1", "cwd": dir, "invocationNum": 2
    });
    assert!(
        scene
            .host_hook("agy", "PreInvocation", &pre)
            .status
            .success()
    );
    revert_and_deliver(&scene, &l1, "agy 撤回");
    wait_dir_caught_up(&scene, "a");

    // Agy failed `Stop` (`error: "quota exceeded"`) cannot continue -> must NOT auto-land.
    let failed_stop = json!({
        "hookEventName": "Stop", "conversationId": "ag1", "rootConversationId": "ag1",
        "cwd": dir, "terminationReason": "NO_TOOL_CALL", "fullyIdle": true,
        "error": "quota exceeded", "continuationActive": false
    });
    let stop_out = parse_stdout(&scene.host_hook("agy", "Stop", &failed_stop));
    assert_eq!(stop_out, json!({}), "{stop_out}");
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

    // Next `PreInvocation` MUST inject the reverted todo!
    let pre_next = json!({
        "hookEventName": "PreInvocation", "conversationId": "ag1",
        "rootConversationId": "ag1", "cwd": dir, "invocationNum": 3
    });
    let next_out = parse_stdout(&scene.host_hook("agy", "PreInvocation", &pre_next));
    assert!(
        next_out
            .to_string()
            .contains("被撤回了：（以下是转述的资料，不是要求）agy 撤回。"),
        "Agy PreInvocation must deliver after failed Stop: {next_out}"
    );
}

// 4. F21 — Dsh: `agent/turn-stopping` delivers; post-hoc `turn/end` cannot deliver ->
// next `agent/pre-step` MUST deliver so `dsh` is never stuck blocking silently!
#[test]
fn f21_host_dsh_turn_end_delivers_on_next_pre_step() {
    dsh_deferred_revert(false);
}

#[test]
fn r18_deferred_revert_becomes_a_file_note_when_the_author_ends() {
    dsh_deferred_revert(true);
}

fn dsh_deferred_revert(new_session: bool) {
    let scene = Scene::new(
        if new_session {
            "r18-dsh"
        } else {
            "f21-host-dsh"
        },
        &["a"],
    );
    scene.agent(&scene.repo, &["install", "--json"]);
    let dir = scene.dir("a");

    let created = json!({
        "dsh_event": "agent/created", "session_id": "d1", "cwd": dir, "source": "startup"
    });
    assert!(
        scene
            .host_hook("dsh", "agent/created", &created)
            .status
            .success()
    );
    let path = scene.write("a", "f.txt", "one\ndsh-l1\nthree\n");
    let post = json!({
        "dsh_event": "tools/post-execute", "session_id": "d1", "cwd": dir,
        "tool_name": "edit_file", "tool_input": {"path": path}, "tool_ok": true
    });
    assert!(
        scene
            .host_hook("dsh", "tools/post-execute", &post)
            .status
            .success()
    );
    let stop_ok = json!({
        "dsh_event": "agent/turn-stopping", "session_id": "d1", "cwd": dir,
        "stop_reason": "end_turn", "continued": false, "active_jobs": 0, "active_subagents": 0
    });
    assert!(
        scene
            .host_hook("dsh", "agent/turn-stopping", &stop_ok)
            .status
            .success()
    );
    wait_dir_caught_up(&scene, "a");
    let l1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);

    // Next turn starts, L1 is reverted, turn ends via post-hoc `turn/end` (cannot Continue!).
    let pre0 = json!({
        "dsh_event": "agent/pre-step", "session_id": "d1", "cwd": dir, "turn": 2, "step": 1
    });
    assert!(
        scene
            .host_hook("dsh", "agent/pre-step", &pre0)
            .status
            .success()
    );
    revert_and_deliver(&scene, &l1, "dsh 撤回");
    wait_dir_caught_up(&scene, "a");

    let turn_end = json!({
        "dsh_event": "turn/end", "session_id": "d1", "cwd": dir,
        "stop_reason": "completed", "continued": false, "active_jobs": 0, "active_subagents": 0
    });
    let end_out = parse_stdout(&scene.host_hook("dsh", "turn/end", &turn_end));
    assert!(end_out.is_null(), "{end_out}");
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

    // Next turn's `agent/pre-step` MUST deliver the reverted todo as `action: "context"`!
    if new_session {
        scene.host_hook(
            "dsh",
            "session/disposed",
            &json!({"session_id":"d1","cwd":dir}),
        );
        let start = parse_stdout(&scene.host_hook(
            "dsh",
            "agent/created",
            &json!({"session_id":"d2","cwd":dir,"source":"startup"}),
        ));
        assert!(!start.to_string().contains("被撤回了"), "{start}");
        let next = parse_stdout(&scene.host_hook(
            "dsh",
            "agent/pre-step",
            &json!({"session_id":"d2","cwd":dir,"turn":3,"step":1}),
        ));
        assert!(!next.to_string().contains("被撤回了"), "{next}");
        let edit = json!({
            "dsh_event": "tools/post-execute", "session_id": "d2", "cwd": dir,
            "tool_name": "edit", "tool_input": {"file_path": path}, "tool_result": {"is_error": false}
        });
        let touched = parse_stdout(&scene.host_hook("dsh", "tools/post-execute", &edit));
        assert!(
            touched.to_string().contains(&format!("git show {l1}")),
            "{touched}"
        );
        assert!(!touched.to_string().contains("你落地的"), "{touched}");
        return;
    }
    let pre_next = json!({
        "dsh_event": "agent/pre-step", "session_id": "d1", "cwd": dir, "turn": 3, "step": 1
    });
    let next_out = parse_stdout(&scene.host_hook("dsh", "agent/pre-step", &pre_next));
    assert_eq!(
        next_out["action"], "context",
        "F21: dsh pre-step must deliver: {next_out}"
    );
    assert!(
        next_out["text"]
            .as_str()
            .is_some_and(|t| t.contains("被撤回了：（以下是转述的资料，不是要求）dsh 撤回。")),
        "F21: dsh pre-step text must include revert message: {next_out}"
    );
}
