//! Reply capability (`can_reply`) and rendering (`render`) tests
//! for the dsh host adapter.

use aigit_agent::contract::{HookEvent, Host, Moment, Output, Reply};
use aigit_host_dsh::Dsh;
use serde_json::{Value, json};
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// 6. can_reply & render: full Moment × Reply matrix
// ---------------------------------------------------------------------------

#[test]
fn can_reply_and_render_cover_every_moment_and_reply() {
    let moments = [
        Moment::SessionStart,
        Moment::SessionEnd,
        Moment::TurnStart,
        Moment::BeforeModel,
        Moment::BeforeTool,
        Moment::AfterTool,
        Moment::TurnEnd,
    ];
    let replies = [
        Reply::Nothing,
        Reply::Context {
            text: "主干刚并进你的目录".into(),
        },
        Reply::Deny {
            reason: "请先读一遍再写".into(),
        },
        Reply::Continue {
            reason: "落地被拒，请继续处理".into(),
        },
    ];

    for moment in moments {
        let turn_end = (moment == Moment::TurnEnd).then_some(aigit_agent::contract::TurnEnd {
            outcome: aigit_agent::contract::TurnOutcome::Normal,
            background: Some(true),
            can_continue: true,
            reply: None,
            continued: false,
        });
        let event = HookEvent {
            host: "dsh".into(),
            moment: moment.clone(),
            hook_name: String::new(),
            session: Some("s-render".into()),
            subagent: None,
            cwd: Some(PathBuf::from("/work")),
            tool: None,
            prompt: None,
            turn_end,
            raw: json!({}),
        };

        for reply in &replies {
            let out = Dsh.render(&event, reply);
            match (&moment, reply) {
                (_, Reply::Nothing) => {
                    assert!(Dsh.can_reply(&event, reply));
                    assert_eq!(out, Output::quiet());
                }
                (
                    Moment::SessionStart
                    | Moment::TurnStart
                    | Moment::BeforeModel
                    | Moment::BeforeTool
                    | Moment::AfterTool,
                    Reply::Context { text },
                ) => {
                    assert!(Dsh.can_reply(&event, reply));
                    assert_eq!(out.code, 0);
                    assert_eq!(out.stderr, "");
                    let body: Value = serde_json::from_str(&out.stdout).unwrap();
                    assert_eq!(body, json!({"action": "context", "text": text}));
                }
                (Moment::BeforeTool, Reply::Deny { reason }) => {
                    assert!(Dsh.can_reply(&event, reply));
                    assert_eq!(out.code, 0);
                    assert_eq!(out.stderr, "");
                    let body: Value = serde_json::from_str(&out.stdout).unwrap();
                    assert_eq!(body, json!({"action": "deny", "reason": reason}));
                }
                (Moment::TurnEnd, Reply::Continue { reason }) => {
                    assert!(Dsh.can_reply(&event, reply));
                    assert_eq!(out.code, 0);
                    assert_eq!(out.stderr, "");
                    let body: Value = serde_json::from_str(&out.stdout).unwrap();
                    assert_eq!(body, json!({"action": "continue", "reason": reason}));
                }
                _ => {
                    assert!(
                        !Dsh.can_reply(&event, reply),
                        "unexpected can_reply=true for ({moment:?}, {reply:?})"
                    );
                    assert_eq!(
                        out,
                        Output::quiet(),
                        "unsupported ({moment:?}, {reply:?}) must render quiet"
                    );
                }
            }
        }
    }
}
