//! Reply capability (`can_reply`) and rendering (`render`) tests
//! for the Claude Code host adapter.

use aigit_host_claude::Claude;
use aigit_host_kit::contract::{HookEvent, Host, Moment, Output, Reply, TurnEnd, TurnOutcome};
use serde_json::{Value, json};
use std::path::PathBuf;

fn make_event(moment: Moment, raw: Value) -> HookEvent {
    let turn_end = (moment == Moment::TurnEnd).then_some(TurnEnd {
        outcome: TurnOutcome::Normal,
        background: Some(true),
        can_continue: true,
        reply: None,
        continued: false,
    });
    HookEvent {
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
        prompt: None,
        turn_end,
        raw,
    }
}

const ALL_MOMENTS: [Moment; 7] = [
    Moment::SessionStart,
    Moment::SessionEnd,
    Moment::TurnStart,
    Moment::BeforeModel,
    Moment::BeforeTool,
    Moment::AfterTool,
    Moment::TurnEnd,
];

#[test]
fn can_reply_covers_all_moments_and_replies() {
    let context = Reply::Context {
        text: "主干已并入 src/a.rs，改前请重读".into(),
    };
    let cont = Reply::Continue {
        reason: "落地未成功，请先解决冲突".into(),
    };
    for moment in &ALL_MOMENTS {
        let event = make_event(moment.clone(), json!({}));
        assert!(Claude.can_reply(&event, &Reply::Nothing));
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
            *moment == Moment::TurnEnd,
            "Continue capability mismatch for {moment:?}"
        );
    }
}

#[test]
fn render_covers_all_moments_and_replies() {
    let context = Reply::Context {
        text: "主干已并入 src/a.rs，改前请重读".into(),
    };
    let cont = Reply::Continue {
        reason: "落地未成功，请先解决冲突".into(),
    };

    for (moment, hook_name) in [
        (Moment::SessionStart, "SessionStart"),
        (Moment::TurnStart, "UserPromptSubmit"),
        (Moment::BeforeTool, "PreToolUse"),
        (Moment::AfterTool, "PostToolUse"),
        (Moment::AfterTool, "PostToolUseFailure"),
    ] {
        let out = Claude.render(
            &make_event(moment, json!({"hook_event_name": hook_name})),
            &context,
        );
        assert_eq!(out.code, 0);
        assert!(out.stderr.is_empty());
        assert_eq!(
            serde_json::from_str::<Value>(&out.stdout).unwrap(),
            json!({
                "hookSpecificOutput": {
                    "hookEventName": hook_name,
                    "additionalContext": "主干已并入 src/a.rs，改前请重读"
                }
            })
        );
    }

    let stop_event = make_event(Moment::TurnEnd, json!({"hook_event_name": "Stop"}));
    let out = Claude.render(&stop_event, &cont);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({"decision": "block", "reason": "落地未成功，请先解决冲突"})
    );

    for moment in &ALL_MOMENTS {
        let ev = make_event(moment.clone(), json!({}));
        assert_eq!(Claude.render(&ev, &Reply::Nothing), Output::quiet());
        for reply in [&context, &cont] {
            if !Claude.can_reply(&ev, reply) {
                assert_eq!(Claude.render(&ev, reply), Output::quiet());
            }
        }
    }
}
