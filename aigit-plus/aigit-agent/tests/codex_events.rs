//! Lifecycle, subagent, stop, unrelated, and validation parse tests for the Codex host adapter.

use aigit_agent::contract::{HookEvent, Host, Moment, Output, Reply, TurnEnd, TurnOutcome};
use aigit_host_codex::Codex;
use serde_json::json;
use std::path::PathBuf;

#[test]
fn parse_session_start_and_turn_start_and_before_model() {
    let host = Codex;

    // 按 Codex Hooks 文档（SessionStartCommandInput）与旧版 adapters/spec.rs
    let session_payload = json!({
        "session_id": "thr_session_1",
        "transcript_path": "/tmp/rollout.jsonl",
        "cwd": "/work/repo",
        "hook_event_name": "SessionStart",
        "model": "gpt-codex",
        "source": "startup"
    });
    let ev = host
        .parse(Some("SessionStart"), &session_payload)
        .unwrap()
        .unwrap();
    assert_eq!(ev.host, "codex");
    assert_eq!(ev.moment, Moment::SessionStart);
    assert_eq!(ev.session.as_deref(), Some("thr_session_1"));
    assert_eq!(ev.cwd, Some(PathBuf::from("/work/repo")));
    assert_eq!(ev.tool, None);
    assert_eq!(ev.turn_end, None);
    assert_eq!(ev.session_source(), Some("startup"));
    assert_eq!(ev.raw, session_payload);

    // 按 Codex Hooks 文档（UserPromptSubmitCommandInput）与旧版 adapters/spec.rs
    let prompt_payload = json!({
        "session_id": "thr_session_1",
        "transcript_path": "/tmp/rollout.jsonl",
        "cwd": "/work/repo",
        "hook_event_name": "UserPromptSubmit",
        "turn_id": "turn_1",
        "prompt": "Fix the parser"
    });
    let ev = host.parse(None, &prompt_payload).unwrap().unwrap();
    assert_eq!(ev.moment, Moment::TurnStart);
    assert_eq!(ev.prompt.as_deref(), Some("Fix the parser"));
    assert_eq!(ev.session.as_deref(), Some("thr_session_1"));
    assert_eq!(ev.cwd, Some(PathBuf::from("/work/repo")));
    assert_eq!(ev.tool, None);
    assert_eq!(ev.turn_end, None);

    // 按 codex-cli 0.173.0 HooksListResponse 枚举与公开文档（PreModelRequest，仅观测）
    let pre_model_payload = json!({
        "session_id": "thr_session_1",
        "cwd": "/work/repo",
        "hook_event_name": "PreModelRequest",
        "turn_id": "turn_1",
        "model": "gpt-codex"
    });
    let ev = host.parse(None, &pre_model_payload).unwrap().unwrap();
    assert_eq!(ev.moment, Moment::BeforeModel);
    assert_eq!(ev.tool, None);
    assert_eq!(ev.turn_end, None);
}

#[test]
fn parse_subagent_identity_and_previous_event_logs() {
    let child = Codex
        .parse(
            Some("PreToolUse"),
            &json!({
                "hook_event_name": "PreToolUse",
                "session_id": "thr-parent",
                "agent_id": "agent-child",
                "agent_type": "reviewer",
                "tool_name": "read_file",
                "tool_input": {"path": "src/lib.rs"}
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        child.subagent.as_ref().unwrap().id.as_deref(),
        Some("agent-child")
    );
    assert_eq!(
        child.subagent.as_ref().unwrap().kind.as_deref(),
        Some("reviewer")
    );

    // Event logs may omit optional fields like hook_name, subagent, or can_continue.
    let old_log = json!({
        "host": "codex",
        "moment": "turn_end",
        "session": "thr-parent",
        "cwd": "/work/repo",
        "tool": null,
        "turn_end": {"outcome": "normal", "background": false, "continued": false},
        "raw": {}
    });
    let restored: HookEvent = serde_json::from_value(old_log).unwrap();
    assert_eq!(restored.hook_name, "");
    assert_eq!(restored.subagent, None);
    let restored_turn_end = restored.turn_end.unwrap();
    assert_eq!(
        restored_turn_end.disposition(),
        aigit_agent::contract::TurnDisposition::Complete
    );
    assert!(!restored_turn_end.can_continue);
}

#[test]
fn parse_stop_dispositions_and_continued() {
    let host = Codex;

    // 按 Codex Hooks 文档（StopCommandInput）与旧版 adapters/spec.rs：正常结束
    let stop_payload = json!({
        "session_id": "thr_5",
        "transcript_path": "/tmp/rollout.jsonl",
        "cwd": "/work/repo",
        "hook_event_name": "Stop",
        "turn_id": "turn_5",
        "model": "gpt-codex",
        "permission_mode": "default",
        "stop_hook_active": false,
        "last_assistant_message": "Done."
    });
    let ev = host.parse(Some("Stop"), &stop_payload).unwrap().unwrap();
    assert_eq!(ev.moment, Moment::TurnEnd);
    assert_eq!(
        ev.turn_end,
        Some(TurnEnd {
            outcome: TurnOutcome::Normal,
            background: None,
            can_continue: true,
            reply: Some("Done.".into()),
            continued: false,
        })
    );

    // 按 Codex Stop 文档：stop_hook_active = true 表示这一轮本身是被 Stop hook 要求接着做的
    let stop_continued_payload = json!({
        "session_id": "thr_5",
        "cwd": "/work/repo",
        "hook_event_name": "Stop",
        "stop_hook_active": true,
        "last_assistant_message": "Resolved conflict."
    });
    let ev = host.parse(None, &stop_continued_payload).unwrap().unwrap();
    assert_eq!(
        ev.turn_end,
        Some(TurnEnd {
            outcome: TurnOutcome::Normal,
            background: None,
            can_continue: true,
            reply: Some("Resolved conflict.".into()),
            continued: true,
        })
    );

    // A complete empty activity inventory is affirmative evidence. The current
    // Codex Stop schema does not provide one, so ordinary Stop remains Unverified.
    let stop_with_idle_inventory = host
        .parse(
            Some("Stop"),
            &json!({
                "hook_event_name": "Stop",
                "background_tasks": []
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        stop_with_idle_inventory.turn_end.unwrap().disposition(),
        aigit_agent::contract::TurnDisposition::Complete
    );

    // payload 不带 hook_event_name 时，回退到命令行 <hook> 参数
    let cli_fallback = json!({
        "session_id": "thr_6",
        "cwd": "/work/repo",
        "stop_hook_active": false
    });
    let ev = host.parse(Some("Stop"), &cli_fallback).unwrap().unwrap();
    assert_eq!(ev.moment, Moment::TurnEnd);
}

#[test]
fn parse_stop_failed_and_waiting_background_variants() {
    let host = Codex;

    // Codex 报告被打断时有明确的未完成证据。
    let stop_interrupted = json!({
        "hook_event_name": "Stop",
        "stop_hook_active": false,
        "interrupted": true
    });
    let ev = host.parse(None, &stop_interrupted).unwrap().unwrap();
    assert_eq!(
        ev.turn_end,
        Some(TurnEnd {
            outcome: TurnOutcome::Failed,
            background: None,
            can_continue: true,
            reply: None,
            continued: false,
        })
    );

    let stop_with_error = host
        .parse(
            Some("Stop"),
            &json!({"hook_event_name": "Stop", "error": "request failed"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        stop_with_error.turn_end.unwrap().disposition(),
        aigit_agent::contract::TurnDisposition::Failed
    );

    let stop_with_background = host
        .parse(
            Some("Stop"),
            &json!({
                "hook_event_name": "Stop",
                "has_background_tasks": true
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        stop_with_background.turn_end.unwrap().disposition(),
        aigit_agent::contract::TurnDisposition::WaitingBackground
    );

    let stop_not_idle = host
        .parse(
            Some("Stop"),
            &json!({"hook_event_name": "Stop", "fully_idle": false}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        stop_not_idle.turn_end.unwrap().disposition(),
        aigit_agent::contract::TurnDisposition::WaitingBackground
    );
}

#[test]
fn parse_unrelated_session_end_interrupt_and_invalid_payloads() {
    let host = Codex;

    // 按 codex-cli 0.173.0 HooksListResponse：与本适配无关的 hook 返回 Ok(None)
    for unrelated in [
        "PostModelRequest",
        "PermissionRequest",
        "PreCompact",
        "PostCompact",
        "SubagentStart",
        "FutureUnknownEvent",
    ] {
        let payload = json!({
            "session_id": "thr_7",
            "cwd": "/work/repo",
            "hook_event_name": unrelated
        });
        assert_eq!(
            host.parse(None, &payload).unwrap(),
            None,
            "expected {unrelated} to be ignored"
        );
    }

    let session_end = host
        .parse(
            Some("SessionEnd"),
            &json!({"hook_event_name": "SessionEnd", "session_id": "thr-ended"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(session_end.moment, Moment::SessionEnd);

    let interrupted = host
        .parse(
            Some("Interrupt"),
            &json!({"hook_event_name": "Interrupt", "session_id": "thr-cut"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(interrupted.moment, Moment::TurnEnd);
    assert_eq!(
        interrupted.turn_end.as_ref().unwrap().disposition(),
        aigit_agent::contract::TurnDisposition::Failed
    );
    let continue_reply = Reply::Continue {
        reason: "retry".into(),
    };
    assert!(!host.can_reply(&interrupted, &continue_reply));
    assert_eq!(host.render(&interrupted, &continue_reply), Output::quiet());

    // 非法输入返回 Err
    assert!(host.parse(None, &json!(["not", "object"])).is_err());
    assert!(host.parse(None, &json!({"session_id": "s"})).is_err());
    assert!(host.parse(None, &json!({"hook_event_name": ""})).is_err());
    assert!(host.parse(None, &json!({"hook_event_name": 123})).is_err());
    assert!(
        host.parse(
            None,
            &json!({"hook_event_name": "SessionStart", "session_id": 42})
        )
        .is_err()
    );
    assert!(
        host.parse(None, &json!({"hook_event_name": "PreToolUse"}))
            .is_err()
    );
    assert!(
        host.parse(
            None,
            &json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": [1, 2]})
        )
        .is_err()
    );
    assert!(
        host.parse(
            None,
            &json!({"hook_event_name": "Stop", "stop_hook_active": "yes"})
        )
        .is_err()
    );
}
