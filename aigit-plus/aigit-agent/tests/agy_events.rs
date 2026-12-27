//! Lifecycle, subagent, pre-invocation, stop, unrelated, and validation parse tests
//! for the Antigravity (`agy`) host adapter.

use aigit_agent::contract::{Host, Moment, TurnEnd, TurnOutcome};
use aigit_host_agy::Agy;
use serde_json::json;
use std::path::Path;

#[test]
fn parse_session_start_and_workspace_fallback() {
    let host = Agy;

    // 按 Antigravity 官方文档 docs/hooks.md "SessionStart" 输入样例
    let payload = json!({
        "hookEventName": "SessionStart",
        "cwd": "/workspace/project",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "workspacePaths": ["/workspace/project"],
        "transcriptPath": "~/.gemini/antigravity/brain/ec33ebf9-0cba-4100-8142-c61503f6c587/.system_generated/logs/transcript.jsonl",
        "artifactDirectoryPath": "~/.gemini/antigravity/brain/ec33ebf9-0cba-4100-8142-c61503f6c587",
        "modelName": "gemini-3.6-flash-medium"
    });
    let ev = host
        .parse(Some("SessionStart"), &payload)
        .unwrap()
        .expect("SessionStart event");
    assert_eq!(ev.host, "agy");
    assert_eq!(ev.moment, Moment::SessionStart);
    assert_eq!(
        ev.session.as_deref(),
        Some("ec33ebf9-0cba-4100-8142-c61503f6c587")
    );
    assert_eq!(ev.cwd.as_deref(), Some(Path::new("/workspace/project")));
    assert_eq!(ev.session_source(), None);
    assert_eq!(ev.tool, None);
    assert_eq!(ev.turn_end, None);
    assert_eq!(ev.raw, payload);

    let sourced = host
        .parse(
            Some("SessionStart"),
            &json!({"hookEventName": "SessionStart", "source": "startup"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(sourced.session_source(), Some("startup"));

    // 按内置技能文档 agy-customizations/docs/hooks.md "SessionStart Contract"
    // 及旧版 ref/crates/aigit-client/src/adapters/hosts/agy.rs `event_dir`：无 cwd 时回退到 workspacePaths[0]
    let no_cwd = json!({
        "hookEventName": "SessionStart",
        "conversationId": "conv-fallback",
        "workspacePaths": ["/workspace/from-list", "/workspace/secondary"],
        "modelName": "auto"
    });
    let ev_fallback = host.parse(None, &no_cwd).unwrap().unwrap();
    assert_eq!(
        ev_fallback.cwd.as_deref(),
        Some(Path::new("/workspace/from-list"))
    );
}

#[test]
fn parse_subagent_identity_from_root_conversation() {
    let child = Agy
        .parse(
            Some("SessionStart"),
            &json!({
                "hookEventName": "SessionStart",
                "conversationId": "child-conversation",
                "rootConversationId": "root-conversation"
            }),
        )
        .unwrap()
        .unwrap();

    assert_eq!(child.session.as_deref(), Some("child-conversation"));
    let normalized = Agy.normalize(&child);
    assert_eq!(
        normalized.event.session.as_deref(),
        Some("root-conversation")
    );
    assert_eq!(normalized.event.subagent, child.subagent);
    assert_eq!(
        child.subagent.as_ref().unwrap().id.as_deref(),
        Some("child-conversation")
    );

    let root = Agy
        .parse(
            Some("SessionStart"),
            &json!({
                "hookEventName": "SessionStart",
                "conversationId": "root-conversation",
                "rootConversationId": "root-conversation"
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(root.subagent, None);
}

#[test]
fn parse_pre_invocation() {
    let host = Agy;

    // 按旧版 ref/crates/aigit-client/src/adapters/tests/unified_pipeline.rs 首轮 PreInvocation(0) 样例
    let first = json!({
        "hookEventName": "PreInvocation",
        "invocationNum": 0,
        "conversationId": "conv-1",
        "cwd": "/workspace/project",
        "lastUserInput": "<USER_REQUEST>\nFix parser\n</USER_REQUEST>"
    });
    let ev0 = host.parse(None, &first).unwrap().unwrap();
    assert_eq!(ev0.moment, Moment::BeforeModel);
    assert_eq!(ev0.session.as_deref(), Some("conv-1"));
    assert_eq!(ev0.cwd.as_deref(), Some(Path::new("/workspace/project")));
    assert_eq!(ev0.tool, None);
    assert_eq!(ev0.turn_end, None);

    // 按 Antigravity 官方文档 docs/hooks.md "PreInvocation" 样例（工具后再次调模型）
    let later = json!({
        "invocationNum": 3,
        "initialNumSteps": 10,
        "hookEventName": "PreInvocation",
        "cwd": "/workspace/project",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "workspacePaths": ["/workspace/project"],
        "modelName": "gemini-3.6-flash-medium",
        "lastUserInput": "Fix the failing unit test"
    });
    let ev3 = host.parse(Some("PreInvocation"), &later).unwrap().unwrap();
    assert_eq!(ev3.moment, Moment::BeforeModel);
}

#[test]
fn parse_stop_complete_waiting_and_continued() {
    let host = Agy;

    let waiting_bg = json!({
        "continuationActive": false,
        "conversationId": "bf0ba1fb-0c22-4a19-b6b3-46c51dc177e9",
        "error": "",
        "executionNum": 0,
        "fullyIdle": false,
        "hookEventName": "Stop",
        "modelName": "gemini-4-hydrogen-low",
        "terminationReason": "NO_TOOL_CALL"
    });
    let ev_bg = host.parse(None, &waiting_bg).unwrap().unwrap();
    assert_eq!(ev_bg.moment, Moment::TurnEnd);
    assert_eq!(
        ev_bg.turn_end,
        Some(TurnEnd {
            outcome: TurnOutcome::Normal,
            background: Some(true),
            can_continue: true,
            reply: None,
            continued: false,
        })
    );

    let final_idle = json!({
        "executionNum": 0,
        "terminationReason": "NO_TOOL_CALL",
        "error": "",
        "fullyIdle": true,
        "continuationActive": false,
        "hookEventName": "Stop",
        "cwd": "/workspace/project",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "workspacePaths": ["/workspace/project"],
        "modelName": "gemini-3.6-flash-medium"
    });
    let ev_idle = host.parse(None, &final_idle).unwrap().unwrap();
    assert_eq!(
        ev_idle.turn_end,
        Some(TurnEnd {
            outcome: TurnOutcome::Normal,
            background: Some(false),
            can_continue: true,
            reply: None,
            continued: false,
        })
    );

    let continued_stop = json!({
        "executionNum": 1,
        "terminationReason": "NO_TOOL_CALL",
        "error": "",
        "fullyIdle": true,
        "continuationActive": true,
        "hookEventName": "Stop",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587"
    });
    let ev_cont = host.parse(None, &continued_stop).unwrap().unwrap();
    assert_eq!(
        ev_cont.turn_end,
        Some(TurnEnd {
            outcome: TurnOutcome::Normal,
            background: Some(false),
            can_continue: true,
            reply: None,
            continued: true,
        })
    );
}

#[test]
fn parse_stop_failed_and_unverified() {
    let host = Agy;

    for reason in [
        "ERROR",
        "USER_CANCELED",
        "MAX_INVOCATIONS",
        "MAX_FORCED_INVOCATIONS",
        "MAX_TOKEN_BUDGET_EXCEEDED",
        "TERMINAL_STEP_TYPE",
        "TERMINAL_CUSTOM_HOOK",
        "INJECTED_RESPONSE",
    ] {
        let p = json!({
            "hookEventName": "Stop",
            "fullyIdle": true,
            "error": "",
            "terminationReason": reason
        });
        let te = host.parse(None, &p).unwrap().unwrap().turn_end.unwrap();
        assert_eq!(
            te.disposition(),
            aigit_agent::contract::TurnDisposition::Failed,
            "{reason} should be Failed"
        );
    }

    let with_err = json!({
        "hookEventName": "Stop",
        "fullyIdle": true,
        "terminationReason": "NO_TOOL_CALL",
        "error": "upstream error"
    });
    assert_eq!(
        host.parse(None, &with_err)
            .unwrap()
            .unwrap()
            .turn_end
            .unwrap()
            .disposition(),
        aigit_agent::contract::TurnDisposition::Failed
    );

    let missing_reason = host
        .parse(
            None,
            &json!({"hookEventName": "Stop", "fullyIdle": true, "error": ""}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        missing_reason.turn_end.unwrap().disposition(),
        aigit_agent::contract::TurnDisposition::Unverified
    );

    let missing_idle = host
        .parse(
            None,
            &json!({
                "hookEventName": "Stop",
                "terminationReason": "NO_TOOL_CALL",
                "error": ""
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        missing_idle.turn_end.unwrap().disposition(),
        aigit_agent::contract::TurnDisposition::Unverified
    );
}

#[test]
fn parse_unrelated_hook_and_invalid_inputs() {
    let host = Agy;

    // 按 docs/hooks.md "PostInvocation"：不相干的 hook 返回 Ok(None)
    let post_inv = json!({
        "hookEventName": "PostInvocation",
        "invocationNum": 1,
        "initialNumSteps": 4,
        "conversationId": "conv-1"
    });
    assert_eq!(host.parse(None, &post_inv).unwrap(), None);
    assert_eq!(
        host.parse(Some("PostInvocation"), &json!({"conversationId": "conv-1"}))
            .unwrap(),
        None
    );

    // payload 不带 hookEventName 时，可用命令行 hook 名补齐
    let cli_named = json!({
        "conversationId": "conv-legacy",
        "workspacePaths": ["/workspace/project"]
    });
    let ev = host
        .parse(Some("SessionStart"), &cli_named)
        .unwrap()
        .unwrap();
    assert_eq!(ev.moment, Moment::SessionStart);

    // 输入不对返回 Err
    assert!(host.parse(None, &json!(["not", "an", "object"])).is_err());
    assert!(host.parse(None, &json!({"conversationId": "c1"})).is_err());
    assert!(
        host.parse(
            Some("Stop"),
            &json!({"hookEventName": "SessionStart", "conversationId": "c1"})
        )
        .is_err()
    );
    assert!(
        host.parse(None, &json!({"hookEventName": "PreToolUse"}))
            .is_err()
    );
    assert!(
        host.parse(
            None,
            &json!({"hookEventName": "PreToolUse", "toolCall": {"name": ""}})
        )
        .is_err()
    );
    assert!(
        host.parse(
            None,
            &json!({"hookEventName": "Stop", "fullyIdle": "false"})
        )
        .is_err()
    );
    assert!(
        host.parse(
            None,
            &json!({"hookEventName": "Stop", "continuationActive": 1})
        )
        .is_err()
    );
    assert!(
        host.parse(
            None,
            &json!({"hookEventName": "SessionStart", "workspacePaths": "not-array"})
        )
        .is_err()
    );
}
