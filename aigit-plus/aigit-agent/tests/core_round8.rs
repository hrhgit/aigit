//! Round 8 (`agentfix8`) integration tests for host background-tool bridging
//! and late `TurnEnd` after `SessionEnd` (state/sidecar/alarm tests migrated
//! to `tests/state_files.rs` and `tests/deliver_words.rs`).

mod common;

use common::Scene;
use serde_json::{Value, json};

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
    let has_bg = |st: &Value| {
        st["session"]["holds"]
            .as_array()
            .is_some_and(|hs| hs.iter().any(|h| h["kind"]["kind"] == "background"))
    };
    assert!(
        has_bg(&scene.state("a")),
        "Codex PreToolUse with background:true must record background lease: {}",
        scene.state("a")
    );

    // 2. agy PreToolUse with `run_workflow` (`background: None`, unknown sync vs async)
    //    must acquire an async-promotable hold immediately and promote to background on PreInvocation.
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
    let st2 = scene2.state("a");
    assert!(
        st2["session"]["holds"]
            .as_array()
            .is_some_and(|hs| hs.iter().any(|h| h["kind"]["may_promote_async"] == true)),
        "agy PreToolUse run_workflow must record async-promotable hold: {st2}"
    );
    let pre_inv = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "c1",
        "rootConversationId": "c1",
        "cwd": scene2.dir("a"),
        "invocationNum": 1
    });
    assert!(
        scene2
            .host_hook("agy", "PreInvocation", &pre_inv)
            .status
            .success()
    );
    assert!(
        has_bg(&scene2.state("a")),
        "agy PreInvocation must promote unclosed run_workflow to background lease: {}",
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
    assert_eq!(
        tool.background,
        Some(false),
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
    assert_eq!(
        tool.background,
        Some(false),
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
