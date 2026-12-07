//! Reply capability (`can_reply`) and rendering (`render`) tests
//! for the Claude Code host adapter.

use aigit_agent::contract::{HookEvent, Host, Moment, Output, Reply, TurnEnd};
use aigit_agent::hosts::claude::Claude;
use serde_json::{Value, json};
use std::path::PathBuf;

#[test]
fn can_reply_and_render_cover_all_moments_and_replies() {
    let nothing = Reply::Nothing;
    let deny = Reply::Deny {
        reason: "src/lib.rs 与主干冲突".into(),
    };
    let context = Reply::Context {
        text: "主干已并入 src/a.rs，改前请重读".into(),
    };
    let cont = Reply::Continue {
        reason: "落地未成功，请先解决冲突".into(),
    };

    let all_moments = [
        Moment::SessionStart,
        Moment::SessionEnd,
        Moment::TurnStart,
        Moment::BeforeModel,
        Moment::BeforeTool,
        Moment::AfterTool,
        Moment::TurnEnd,
    ];

    let make_event = |moment: Moment, raw: Value| HookEvent {
        host: "claude".into(),
        moment,
        hook_name: raw
            .get("hook_event_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        session: Some("s-1".into()),
        subagent: None,
        cwd: Some(PathBuf::from("/work/demo")),
        tool: None,
        turn_end: (moment == Moment::TurnEnd).then_some(TurnEnd {
            settled: Some(false),
            can_continue: true,
            continued: false,
        }),
        raw,
    };

    for moment in all_moments {
        let event = make_event(moment, json!({}));
        assert!(Claude.can_reply(&event, &nothing));
        assert_eq!(
            Claude.can_reply(&event, &deny),
            moment == Moment::BeforeTool,
            "Deny capability mismatch for {moment:?}"
        );
        assert_eq!(
            Claude.can_reply(&event, &context),
            matches!(
                moment,
                Moment::SessionStart | Moment::TurnStart | Moment::BeforeTool | Moment::AfterTool
            ),
            "Context capability mismatch for {moment:?}"
        );
        assert_eq!(
            Claude.can_reply(&event, &cont),
            moment == Moment::TurnEnd,
            "Continue capability mismatch for {moment:?}"
        );
    }

    // 1. SessionStart + Context（按官方文档 hooks.md#sessionstart-decision-control）
    let out = Claude.render(
        &make_event(
            Moment::SessionStart,
            json!({"hook_event_name": "SessionStart"}),
        ),
        &context,
    );
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": "主干已并入 src/a.rs，改前请重读"
            }
        })
    );

    // 2. TurnStart (UserPromptSubmit) + Context（按官方文档 hooks.md#userpromptsubmit-decision-control）
    let out = Claude.render(
        &make_event(
            Moment::TurnStart,
            json!({"hook_event_name": "UserPromptSubmit"}),
        ),
        &context,
    );
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "UserPromptSubmit",
                "additionalContext": "主干已并入 src/a.rs，改前请重读"
            }
        })
    );

    // 3. BeforeTool (PreToolUse) + Deny（按官方文档 hooks.md#pretooluse-decision-control）
    let pre_event = make_event(Moment::BeforeTool, json!({"hook_event_name": "PreToolUse"}));
    let out = Claude.render(&pre_event, &deny);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": "src/lib.rs 与主干冲突"
            }
        })
    );

    // 4. BeforeTool (PreToolUse) + Context（按官方文档 hooks.md#pretooluse-decision-control）
    let out = Claude.render(&pre_event, &context);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "additionalContext": "主干已并入 src/a.rs，改前请重读"
            }
        })
    );

    // 5. AfterTool (PostToolUse) + Context（按官方文档 hooks.md#posttooluse-decision-control）
    let out = Claude.render(
        &make_event(Moment::AfterTool, json!({"hook_event_name": "PostToolUse"})),
        &context,
    );
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": "主干已并入 src/a.rs，改前请重读"
            }
        })
    );

    // 6. AfterTool (PostToolUseFailure) + Context（按官方文档 hooks.md#posttoolusefailure-decision-control）
    let out = Claude.render(
        &make_event(
            Moment::AfterTool,
            json!({"hook_event_name": "PostToolUseFailure"}),
        ),
        &context,
    );
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUseFailure",
                "additionalContext": "主干已并入 src/a.rs，改前请重读"
            }
        })
    );

    // 7. TurnEnd (Stop) + Continue（按官方文档 hooks.md#stop-decision-control）
    let stop_event = make_event(Moment::TurnEnd, json!({"hook_event_name": "Stop"}));
    let out = Claude.render(&stop_event, &cont);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "decision": "block",
            "reason": "落地未成功，请先解决冲突"
        })
    );

    // 8. 所有带不回的组合和 Reply::Nothing 一律 Output::quiet()
    for moment in all_moments {
        let ev = make_event(moment, json!({}));
        assert_eq!(Claude.render(&ev, &nothing), Output::quiet());
        for reply in [&deny, &context, &cont] {
            if !Claude.can_reply(&ev, reply) {
                assert_eq!(
                    Claude.render(&ev, reply),
                    Output::quiet(),
                    "unsupported ({moment:?}, {reply:?}) must render quiet"
                );
            }
        }
    }
}
