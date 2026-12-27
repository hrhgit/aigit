//! Reply capability (`can_reply`) and rendering (`render`) tests
//! for the Antigravity (`agy`) host adapter.

use aigit_agent::contract::{HookEvent, Host, Moment, Reply, TurnEnd, TurnOutcome};
use aigit_host_agy::Agy;
use serde_json::{Value, json};
use std::path::PathBuf;

fn make_event(moment: Moment, background: bool) -> HookEvent {
    let turn_end = (moment == Moment::TurnEnd).then_some(TurnEnd {
        outcome: TurnOutcome::Normal,
        background: Some(background),
        can_continue: true,
        reply: None,
        continued: false,
    });
    HookEvent {
        host: "agy".into(),
        moment,
        hook_name: String::new(),
        session: Some("conv-1".into()),
        subagent: None,
        cwd: Some(PathBuf::from("/workspace/project")),
        tool: None,
        prompt: None,
        turn_end,
        raw: json!({}),
    }
}

#[test]
fn can_reply_covers_all_moments_and_replies() {
    let host = Agy;
    let context = Reply::Context {
        text: "Main branch merged into your workspace.".into(),
    };
    let cont = Reply::Continue {
        reason: "Landing rejected due to conflict; please resolve.".into(),
    };

    for moment in [
        Moment::SessionStart,
        Moment::SessionEnd,
        Moment::TurnStart,
        Moment::BeforeModel,
        Moment::BeforeTool,
        Moment::AfterTool,
        Moment::TurnEnd,
    ] {
        let event = make_event(moment.clone(), true);
        assert!(host.can_reply(&event, &Reply::Nothing));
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
}

#[test]
fn render_covers_all_moments_and_replies() {
    let host = Agy;
    let context = Reply::Context {
        text: "Main branch merged into your workspace.".into(),
    };
    let cont = Reply::Continue {
        reason: "Landing rejected due to conflict; please resolve.".into(),
    };

    for moment in [Moment::SessionStart, Moment::BeforeModel] {
        let out = host.render(&make_event(moment.clone(), false), &context);
        assert_eq!(out.code, 0);
        assert!(out.stderr.is_empty());
        assert_eq!(
            serde_json::from_str::<Value>(&out.stdout).unwrap(),
            json!({
                "injectSteps": [{
                    "systemMessage": {"systemMessage": "Main branch merged into your workspace."}
                }]
            })
        );
        for unsupported in [&Reply::Nothing, &cont] {
            let noop = host.render(&make_event(moment.clone(), false), unsupported);
            assert_eq!(noop.code, 0);
            assert_eq!(
                serde_json::from_str::<Value>(&noop.stdout).unwrap(),
                json!({})
            );
        }
    }

    for non_blocking in [&Reply::Nothing, &context, &cont] {
        let out_allow = host.render(&make_event(Moment::BeforeTool, false), non_blocking);
        assert_eq!(out_allow.code, 0);
        assert!(out_allow.stderr.is_empty());
        assert_eq!(
            serde_json::from_str::<Value>(&out_allow.stdout).unwrap(),
            json!({ "decision": "allow" })
        );
    }

    for reply in [&Reply::Nothing, &context, &cont] {
        let out_after = host.render(&make_event(Moment::AfterTool, false), reply);
        assert_eq!(out_after.code, 0);
        assert_eq!(
            serde_json::from_str::<Value>(&out_after.stdout).unwrap(),
            json!({})
        );
    }

    let out_cont = host.render(&make_event(Moment::TurnEnd, false), &cont);
    assert_eq!(out_cont.code, 0);
    assert!(out_cont.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out_cont.stdout).unwrap(),
        json!({
            "decision": "continue",
            "reason": "Landing rejected due to conflict; please resolve."
        })
    );
    for non_cont in [&Reply::Nothing, &context] {
        let out_stop = host.render(&make_event(Moment::TurnEnd, false), non_cont);
        assert_eq!(out_stop.code, 0);
        assert_eq!(
            serde_json::from_str::<Value>(&out_stop.stdout).unwrap(),
            json!({})
        );
    }
    assert_eq!(
        serde_json::from_str::<Value>(
            &host
                .render(&make_event(Moment::TurnStart, false), &Reply::Nothing)
                .stdout
        )
        .unwrap(),
        json!({})
    );
}
