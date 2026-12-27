//! Lifecycle, stop, unrelated, and validation parse tests for the Claude Code host adapter.

use aigit_host_claude::Claude;
use aigit_host_kit::contract::{Host, Moment, Output, Reply, TurnEnd, TurnOutcome};
use serde_json::json;
use std::path::Path;

#[test]
fn parse_session_start() {
    // 按官方文档 code.claude.com/docs/en/hooks#sessionstart-input
    let payload = json!({
        "session_id": "abc123",
        "transcript_path": "/Users/dev/.claude/projects/demo/00893aaf.jsonl",
        "cwd": "/work/demo",
        "hook_event_name": "SessionStart",
        "source": "resume",
        "model": "claude-opus-5",
        "seconds_since_last_response": 5400,
        "context_tokens": 182340,
        "prompt_cache_likely_expired": true,
        "estimated_cache_write_usd": 1.1396
    });

    let event = Claude
        .parse(Some("SessionStart"), &payload)
        .expect("parse SessionStart")
        .expect("SessionStart is handled");

    assert_eq!(event.host, "claude");
    assert_eq!(event.moment, Moment::SessionStart);
    assert_eq!(event.session.as_deref(), Some("abc123"));
    assert_eq!(event.cwd.as_deref(), Some(Path::new("/work/demo")));
    assert!(event.tool.is_none());
    assert!(event.turn_end.is_none());
    assert_eq!(event.raw, payload);

    // 压缩后重新开始会话（source = "compact"），同属 SessionStart。
    let compact = json!({
        "session_id": "abc123",
        "cwd": "/work/demo",
        "hook_event_name": "SessionStart",
        "source": "compact"
    });
    let compact_ev = Claude.parse(None, &compact).unwrap().unwrap();
    assert_eq!(compact_ev.moment, Moment::SessionStart);
}

#[test]
fn parse_user_prompt_submit() {
    // 按官方文档 code.claude.com/docs/en/hooks#userpromptsubmit-input
    let payload = json!({
        "session_id": "abc123",
        "transcript_path": "/Users/dev/.claude/projects/demo/00893aaf.jsonl",
        "cwd": "/work/demo",
        "permission_mode": "default",
        "hook_event_name": "UserPromptSubmit",
        "prompt": "Write a function to calculate the factorial of a number"
    });

    let event = Claude
        .parse(Some("UserPromptSubmit"), &payload)
        .expect("parse UserPromptSubmit")
        .expect("UserPromptSubmit is handled");

    assert_eq!(event.host, "claude");
    assert_eq!(event.moment, Moment::TurnStart);
    assert_eq!(
        event.prompt.as_deref(),
        Some("Write a function to calculate the factorial of a number")
    );
    assert_eq!(event.session.as_deref(), Some("abc123"));
    assert_eq!(event.cwd.as_deref(), Some(Path::new("/work/demo")));
    assert!(event.tool.is_none());
    assert!(event.turn_end.is_none());
}

#[test]
fn parse_stop_variants() {
    // 1. 后台任务仍在跑、且由上一轮 Stop hook 续行（按官方文档 code.claude.com/docs/en/hooks#stop-input）
    let active_bg = Claude
        .parse(
            Some("Stop"),
            &json!({
                "session_id": "abc123",
                "transcript_path": "~/.claude/projects/demo/00893aaf.jsonl",
                "cwd": "/work/demo",
                "permission_mode": "default",
                "hook_event_name": "Stop",
                "stop_hook_active": true,
                "last_assistant_message": "I've completed the refactoring.",
                "background_tasks": [
                    {
                        "id": "task-001",
                        "type": "shell",
                        "status": "running",
                        "description": "tail logs",
                        "command": "tail -f /var/log/syslog"
                    }
                ],
                "session_crons": [
                    {
                        "id": "cron-001",
                        "schedule": "0 9 * * 1-5",
                        "recurring": true,
                        "prompt": "check the build"
                    }
                ]
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(active_bg.moment, Moment::TurnEnd);
    assert_eq!(
        active_bg.turn_end,
        Some(TurnEnd {
            outcome: TurnOutcome::Normal,
            background: Some(true),
            can_continue: true,
            reply: Some("I've completed the refactoring.".into()),
            continued: true,
        })
    );

    // 2. 没有后台任务（仅有定时任务 session_crons 仍算 Complete）
    let complete = Claude
        .parse(
            Some("Stop"),
            &json!({
                "session_id": "abc123",
                "cwd": "/work/demo",
                "hook_event_name": "Stop",
                "stop_hook_active": false,
                "last_assistant_message": "Done.",
                "background_tasks": [],
                "session_crons": [
                    {
                        "id": "cron-001",
                        "schedule": "0 9 * * 1-5",
                        "recurring": true,
                        "prompt": "check the build"
                    }
                ]
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        complete.turn_end,
        Some(TurnEnd {
            outcome: TurnOutcome::Normal,
            background: Some(false),
            can_continue: true,
            reply: Some("Done.".into()),
            continued: false,
        })
    );

    // 3. 旧版 payload 不含 background_tasks 字段，无法判断后台是否已清空。
    let legacy = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "Stop",
                "session_id": "s-legacy",
                "stop_hook_active": false
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        legacy.turn_end,
        Some(TurnEnd {
            outcome: TurnOutcome::Normal,
            background: None,
            can_continue: true,
            reply: None,
            continued: false,
        })
    );
}

#[test]
fn parse_unrelated_hooks_return_none() {
    // 按官方文档 code.claude.com/docs/en/hooks#hook-lifecycle
    for name in [
        "SubagentStart",
        "PreCompact",
        "PostCompact",
        "Notification",
        "PermissionRequest",
        "PermissionDenied",
        "TaskCreated",
        "TaskCompleted",
        "TeammateIdle",
        "FileChanged",
        "CwdChanged",
        "FutureUnknownEvent",
    ] {
        let payload = json!({
            "session_id": "abc123",
            "cwd": "/work/demo",
            "hook_event_name": name
        });
        assert_eq!(
            Claude.parse(Some(name), &payload),
            Ok(None),
            "unrelated event {name} should return Ok(None)"
        );
    }

    let stop_failure = Claude
        .parse(
            Some("StopFailure"),
            &json!({"hook_event_name": "StopFailure", "session_id": "s-api-error"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(stop_failure.moment, Moment::TurnEnd);
    assert_eq!(
        stop_failure.turn_end,
        Some(TurnEnd {
            outcome: TurnOutcome::Failed,
            background: None,
            can_continue: false,
            reply: None,
            continued: false,
        })
    );
    let reply = Reply::Continue {
        reason: "retry".into(),
    };
    assert!(!Claude.can_reply(&stop_failure, &reply));
    assert_eq!(Claude.render(&stop_failure, &reply), Output::quiet());

    let session_end = Claude
        .parse(
            Some("SessionEnd"),
            &json!({"hook_event_name": "SessionEnd", "session_id": "s-ended"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(session_end.moment, Moment::SessionEnd);

    // S-08: PostToolBatch maps to BeforeModel to separate parallel tool batches.
    let batch_end = Claude
        .parse(
            Some("PostToolBatch"),
            &json!({"hook_event_name": "PostToolBatch", "session_id": "s-batch", "cwd": "/work/demo"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(batch_end.moment, Moment::BeforeModel);
    assert_eq!(batch_end.session.as_deref(), Some("s-batch"));
    assert!(!Claude.can_reply(&batch_end, &Reply::Context { text: "hi".into() }));
}

#[test]
fn parse_cli_hook_fallback_and_validation_errors() {
    // 当 payload 缺少 hook_event_name 时，回退使用命令行参数 hook。
    let via_arg = Claude
        .parse(Some("Stop"), &json!({"session_id": "s-1"}))
        .unwrap()
        .unwrap();
    assert_eq!(via_arg.moment, Moment::TurnEnd);

    // 输入不对返回 Err(原因)。
    assert!(Claude.parse(None, &json!(["not", "object"])).is_err());
    assert!(Claude.parse(None, &json!("hello")).is_err());
    assert!(Claude.parse(None, &json!({})).is_err());
    assert!(Claude.parse(None, &json!({"hook_event_name": ""})).is_err());
    assert!(Claude.parse(None, &json!({"hook_event_name": 42})).is_err());
    assert!(
        Claude
            .parse(None, &json!({"hook_event_name": "PreToolUse"}))
            .is_err()
    );
    assert!(
        Claude
            .parse(
                None,
                &json!({"hook_event_name": "PreToolUse", "tool_name": "Edit", "tool_input": []})
            )
            .is_err()
    );
    assert!(
        Claude
            .parse(
                None,
                &json!({"hook_event_name": "SessionStart", "session_id": 123})
            )
            .is_err()
    );
    assert!(
        Claude
            .parse(
                None,
                &json!({"hook_event_name": "Stop", "stop_hook_active": "yes"})
            )
            .is_err()
    );
    assert!(
        Claude
            .parse(
                None,
                &json!({"hook_event_name": "Stop", "background_tasks": {}})
            )
            .is_err()
    );
}
