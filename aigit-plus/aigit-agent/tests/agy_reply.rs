//! Reply capability (`can_reply`) and rendering (`render`) tests
//! for the Antigravity (`agy`) host adapter.

use aigit_agent::{
    contract::{HookEvent, Host, Moment, Reply, TurnEnd},
    hosts::agy::Agy,
};
use serde_json::{Value, json};
use std::path::PathBuf;

#[test]
fn can_reply_and_render_cover_all_moments_and_replies() {
    let host = Agy;
    let deny = Reply::Deny {
        reason: "src/x.rs conflicts with main".into(),
    };
    let context = Reply::Context {
        text: "Main branch merged into your workspace.".into(),
    };
    let cont = Reply::Continue {
        reason: "Landing rejected due to conflict; please resolve.".into(),
    };

    // 核对每个时刻的 can_reply 矩阵
    for moment in [
        Moment::SessionStart,
        Moment::SessionEnd,
        Moment::TurnStart,
        Moment::BeforeModel,
        Moment::BeforeTool,
        Moment::AfterTool,
        Moment::TurnEnd,
    ] {
        let event = HookEvent {
            host: "agy".into(),
            moment,
            hook_name: String::new(),
            session: None,
            subagent: None,
            cwd: None,
            tool: None,
            turn_end: (moment == Moment::TurnEnd).then_some(TurnEnd {
                settled: Some(false),
                can_continue: true,
                continued: false,
            }),
            raw: json!({}),
        };
        assert!(host.can_reply(&event, &Reply::Nothing));
        assert_eq!(
            host.can_reply(&event, &deny),
            moment == Moment::BeforeTool,
            "Deny at {moment:?}"
        );
        assert_eq!(
            host.can_reply(&event, &context),
            matches!(moment, Moment::SessionStart | Moment::BeforeModel),
            "Context at {moment:?}"
        );
        assert_eq!(
            host.can_reply(&event, &cont),
            moment == Moment::TurnEnd,
            "Continue at {moment:?}"
        );
    }

    let make_event = |moment: Moment| HookEvent {
        host: "agy".into(),
        moment,
        hook_name: String::new(),
        session: Some("conv-1".into()),
        subagent: None,
        cwd: Some(PathBuf::from("/workspace/project")),
        tool: None,
        turn_end: (moment == Moment::TurnEnd).then_some(TurnEnd {
            settled: Some(true),
            can_continue: true,
            continued: false,
        }),
        raw: json!({}),
    };

    // 1. SessionStart 与 BeforeModel (PreInvocation) 带回 Context（按 docs/hooks.md "injectSteps" 协议）
    for moment in [Moment::SessionStart, Moment::BeforeModel] {
        let out = host.render(&make_event(moment), &context);
        assert_eq!(out.code, 0);
        assert!(out.stderr.is_empty());
        let body: Value = serde_json::from_str(&out.stdout).unwrap();
        assert_eq!(
            body,
            json!({
                "injectSteps": [
                    {
                        "systemMessage": {
                            "systemMessage": "Main branch merged into your workspace."
                        }
                    }
                ]
            })
        );

        // 无话可说或不支持的 Reply 输出无操作 JSON `{}`
        for unsupported in [&Reply::Nothing, &deny, &cont] {
            let noop = host.render(&make_event(moment), unsupported);
            assert_eq!(noop.code, 0);
            assert_eq!(
                serde_json::from_str::<Value>(&noop.stdout).unwrap(),
                json!({})
            );
        }
    }

    // 2. BeforeTool (PreToolUse)：拦一次输出 decision=deny，放行输出 decision=allow（不触发人工确认框）
    // （按 docs/hooks.md "PreToolUse" 输出协议）
    let out_deny = host.render(&make_event(Moment::BeforeTool), &deny);
    assert_eq!(out_deny.code, 0);
    assert!(out_deny.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out_deny.stdout).unwrap(),
        json!({
            "decision": "deny",
            "reason": "src/x.rs conflicts with main"
        })
    );

    for non_blocking in [&Reply::Nothing, &context, &cont] {
        let out_allow = host.render(&make_event(Moment::BeforeTool), non_blocking);
        assert_eq!(out_allow.code, 0);
        assert!(out_allow.stderr.is_empty());
        assert_eq!(
            serde_json::from_str::<Value>(&out_allow.stdout).unwrap(),
            json!({ "decision": "allow" })
        );
    }

    // 3. AfterTool (PostToolUse)：带不回 Context，始终回 `{}`（按 docs/hooks.md "PostToolUse"）
    for reply in [&Reply::Nothing, &context, &deny, &cont] {
        let out_after = host.render(&make_event(Moment::AfterTool), reply);
        assert_eq!(out_after.code, 0);
        assert_eq!(
            serde_json::from_str::<Value>(&out_after.stdout).unwrap(),
            json!({})
        );
    }

    // 4. TurnEnd (Stop)：让回合接着做回 decision=continue，正常停下回 `{}`
    // （按 docs/hooks.md "Stop" 与 docs/build-plugins.md "Lifecycle hooks"）
    let out_cont = host.render(&make_event(Moment::TurnEnd), &cont);
    assert_eq!(out_cont.code, 0);
    assert!(out_cont.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out_cont.stdout).unwrap(),
        json!({
            "decision": "continue",
            "reason": "Landing rejected due to conflict; please resolve."
        })
    );

    for non_cont in [&Reply::Nothing, &context, &deny] {
        let out_stop = host.render(&make_event(Moment::TurnEnd), non_cont);
        assert_eq!(out_stop.code, 0);
        assert_eq!(
            serde_json::from_str::<Value>(&out_stop.stdout).unwrap(),
            json!({})
        );
    }

    // 无对应事件时也始终输出合法 JSON。
    assert_eq!(
        serde_json::from_str::<Value>(
            &host
                .render(&make_event(Moment::TurnStart), &Reply::Nothing)
                .stdout
        )
        .unwrap(),
        json!({})
    );
}
