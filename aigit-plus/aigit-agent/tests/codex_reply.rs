//! Reply capability (`can_reply`) and rendering (`render`) tests
//! for the Codex host adapter.

use aigit_agent::contract::{HookEvent, Host, Moment, Output, Reply, TurnEnd, TurnOutcome};
use aigit_host_codex::Codex;
use serde_json::{Value, json};
use std::path::PathBuf;

fn event_for(moment: Moment) -> HookEvent {
    let turn_end = (moment == Moment::TurnEnd).then_some(TurnEnd {
        outcome: TurnOutcome::Normal,
        background: Some(false),
        can_continue: true,
        reply: None,
        continued: false,
    });
    HookEvent {
        host: "codex".into(),
        moment,
        hook_name: String::new(),
        session: Some("thr_render".into()),
        subagent: None,
        cwd: Some(PathBuf::from("/work/repo")),
        tool: None,
        prompt: None,
        turn_end,
        raw: json!({}),
    }
}

#[test]
fn render_supported_moments_and_replies() {
    let host = Codex;
    for (moment, event_name, text) in [
        (Moment::SessionStart, "SessionStart", "请按步骤提交"),
        (Moment::TurnStart, "UserPromptSubmit", "主干已更新"),
        (
            Moment::BeforeTool,
            "PreToolUse",
            "另一个改动也在改 src/lib.rs",
        ),
        (
            Moment::AfterTool,
            "PostToolUse",
            "主干刚并进目录，src/a.rs 已更新",
        ),
    ] {
        let ev = event_for(moment);
        let reply = Reply::Context { text: text.into() };
        assert!(host.can_reply(&ev, &reply));
        let out = host.render(&ev, &reply);
        assert_eq!(out.code, 0);
        assert!(out.stderr.is_empty());
        assert_eq!(
            serde_json::from_str::<Value>(&out.stdout).unwrap(),
            json!({
                "hookSpecificOutput": {
                    "hookEventName": event_name,
                    "additionalContext": text
                }
            })
        );
    }

    // TurnEnd (Stop) -> Continue（按 Codex Stop 文档与旧版 adapters/spec.rs：平铺 decision=block）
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
}

#[test]
fn unsupported_moments_and_empty_replies_render_quiet() {
    let host = Codex;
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
        Reply::Context {
            text: "note".into(),
        },
        Reply::Continue {
            reason: "keep going".into(),
        },
    ];
    for moment in all_moments {
        let ev = event_for(moment.clone());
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
