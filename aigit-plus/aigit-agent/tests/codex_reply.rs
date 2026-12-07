//! Reply capability (`can_reply`) and rendering (`render`) tests
//! for the Codex host adapter.

use aigit_agent::contract::{HookEvent, Host, Moment, Output, Reply, TurnEnd};
use aigit_agent::hosts::codex::Codex;
use serde_json::{Value, json};
use std::path::PathBuf;

#[test]
fn can_reply_and_render_cover_all_moments_and_replies() {
    let host = Codex;
    let event_for = |moment: Moment| HookEvent {
        host: "codex".into(),
        moment,
        hook_name: String::new(),
        session: Some("thr_render".into()),
        subagent: None,
        cwd: Some(PathBuf::from("/work/repo")),
        tool: None,
        turn_end: (moment == Moment::TurnEnd).then_some(TurnEnd {
            settled: Some(true),
            can_continue: true,
            continued: false,
        }),
        raw: json!({}),
    };

    // 1. SessionStart -> Context（按 Codex Hooks 文档与旧版 adapters/spec.rs）
    let ev = event_for(Moment::SessionStart);
    let reply = Reply::Context {
        text: "请按步骤提交".into(),
    };
    assert!(host.can_reply(&ev, &reply));
    let out = host.render(&ev, &reply);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": "请按步骤提交"
            }
        })
    );

    // 2. TurnStart (UserPromptSubmit) -> Context
    let ev = event_for(Moment::TurnStart);
    let reply = Reply::Context {
        text: "主干已更新".into(),
    };
    assert!(host.can_reply(&ev, &reply));
    let out = host.render(&ev, &reply);
    assert_eq!(out.code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "UserPromptSubmit",
                "additionalContext": "主干已更新"
            }
        })
    );

    // 3. BeforeTool (PreToolUse) -> Deny 与 Context
    let ev = event_for(Moment::BeforeTool);
    let deny = Reply::Deny {
        reason: "src/lib.rs 与主干冲突，请先合并主干".into(),
    };
    assert!(host.can_reply(&ev, &deny));
    let out = host.render(&ev, &deny);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": "src/lib.rs 与主干冲突，请先合并主干"
            }
        })
    );

    let pre_ctx = Reply::Context {
        text: "另一个改动也在改 src/lib.rs".into(),
    };
    assert!(host.can_reply(&ev, &pre_ctx));
    let out = host.render(&ev, &pre_ctx);
    assert_eq!(out.code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "additionalContext": "另一个改动也在改 src/lib.rs"
            }
        })
    );

    // 4. AfterTool (PostToolUse) -> Context
    let ev = event_for(Moment::AfterTool);
    let post_ctx = Reply::Context {
        text: "主干刚并进目录，src/a.rs 已更新".into(),
    };
    assert!(host.can_reply(&ev, &post_ctx));
    let out = host.render(&ev, &post_ctx);
    assert_eq!(out.code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": "主干刚并进目录，src/a.rs 已更新"
            }
        })
    );

    // 5. TurnEnd (Stop) -> Continue（按 Codex Stop 文档与旧版 adapters/spec.rs：平铺 decision=block）
    let ev = event_for(Moment::TurnEnd);
    let cont = Reply::Continue {
        reason: "落地失败，请先解决冲突".into(),
    };
    assert!(host.can_reply(&ev, &cont));
    let out = host.render(&ev, &cont);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "decision": "block",
            "reason": "落地失败，请先解决冲突"
        })
    );

    // 6. 所有不支持的组合、Reply::Nothing、空文本一律静默（Output::quiet()）
    let all_moments = [
        Moment::SessionStart,
        Moment::SessionEnd,
        Moment::TurnStart,
        Moment::BeforeModel,
        Moment::BeforeTool,
        Moment::AfterTool,
        Moment::TurnEnd,
    ];
    let all_replies = [
        Reply::Nothing,
        Reply::Deny {
            reason: "blocked".into(),
        },
        Reply::Context {
            text: "note".into(),
        },
        Reply::Continue {
            reason: "keep going".into(),
        },
    ];
    for moment in all_moments {
        let ev = event_for(moment);
        assert!(host.can_reply(&ev, &Reply::Nothing));
        assert_eq!(host.render(&ev, &Reply::Nothing), Output::quiet());

        for reply in &all_replies {
            if !host.can_reply(&ev, reply) {
                assert_eq!(
                    host.render(&ev, reply),
                    Output::quiet(),
                    "unsupported ({moment:?}, {reply:?}) must render quiet"
                );
            }
        }
    }

    assert!(!host.can_reply(
        &event_for(Moment::BeforeModel),
        &Reply::Context {
            text: "ignored".into()
        }
    ));
    assert!(!host.can_reply(
        &event_for(Moment::TurnEnd),
        &Reply::Context {
            text: "not allowed on Stop".into()
        }
    ));
    assert_eq!(
        host.render(
            &event_for(Moment::AfterTool),
            &Reply::Context {
                text: String::new()
            }
        ),
        Output::quiet()
    );
}
