//! Lifecycle, pre-step, turn-end, unrelated, and validation parse tests for the dsh host adapter.

use aigit_agent::contract::{Host, Moment, Reply};
use aigit_agent::hosts::dsh::Dsh;
use serde_json::json;
use std::path::Path;

// ---------------------------------------------------------------------------
// 1. parse: session-start (`agent/created` & `compaction/end`)
// ---------------------------------------------------------------------------

#[test]
fn parse_session_start_from_agent_created_and_compaction() {
    // 按 @deepseek-ai/dsh-agent 的 runtime-types.d.ts（Events['agent/created']，
    // source: 'startup' | 'resume' | 'clear' | 'compact'）及 hosts/dsh 桥接载荷。
    let startup = json!({
        "hook": "session-start",
        "dsh_event": "agent/created",
        "session_id": "session-1111-2222",
        "cwd": "/work/repo-a",
        "source": "startup"
    });
    let ev = Dsh
        .parse(Some("session-start"), &startup)
        .expect("parse ok")
        .expect("relevant hook");
    assert_eq!(ev.host, "dsh");
    assert_eq!(ev.moment, Moment::SessionStart);
    assert_eq!(ev.session.as_deref(), Some("session-1111-2222"));
    assert_eq!(ev.cwd.as_deref(), Some(Path::new("/work/repo-a")));
    assert_eq!(ev.tool, None);
    assert_eq!(ev.turn_end, None);
    assert_eq!(ev.raw, startup);

    // 直接传 dsh 原生 Cordis 事件名 `agent/created` 也应识别为 SessionStart。
    let resume = json!({
        "session_id": "session-1111-2222",
        "cwd": "/work/repo-a",
        "source": "resume"
    });
    let ev_resume = Dsh
        .parse(Some("agent/created"), &resume)
        .expect("parse ok")
        .expect("relevant hook");
    assert_eq!(ev_resume.moment, Moment::SessionStart);

    // 按 @deepseek-ai/dsh-compaction-basic（session.append('compaction/end', lifecycle)）：
    // 无 error 字段代表压缩成功，对应压缩后重开上下文；有 error 字段时不算重开，返回 Ok(None)。
    let compacted = json!({
        "session_id": "session-1111-2222",
        "cwd": "/work/repo-a",
        "source": "compact"
    });
    let ev_compact = Dsh
        .parse(Some("compaction/end"), &compacted)
        .expect("parse ok")
        .expect("relevant hook");
    assert_eq!(ev_compact.moment, Moment::SessionStart);

    let failed_compact = json!({
        "session_id": "session-1111-2222",
        "cwd": "/work/repo-a",
        "error": "summarizer failed"
    });
    assert_eq!(
        Dsh.parse(Some("compaction/end"), &failed_compact)
            .expect("parse ok"),
        None
    );
}

#[test]
fn parse_session_end_and_subagent_identity() {
    let ended = Dsh
        .parse(
            Some("session-end"),
            &json!({
                "hook": "session-end",
                "dsh_event": "session/disposed",
                "session_id": "session-ended"
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(ended.moment, Moment::SessionEnd);
    assert!(!Dsh.can_reply(
        &ended,
        &Reply::Context {
            text: "too late".into(),
        }
    ));

    let child_tool = Dsh
        .parse(
            Some("before-tool"),
            &json!({
                "tool_name": "read",
                "subagent": {"id": "child-session", "kind": "reviewer"}
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        child_tool.subagent,
        Some(aigit_agent::contract::Subagent {
            id: Some("child-session".into()),
            kind: Some("reviewer".into()),
        })
    );
}

// ---------------------------------------------------------------------------
// 2. parse: turn-start & before-model (`agent/pre-step`)
// ---------------------------------------------------------------------------

#[test]
fn parse_turn_start_and_before_model_from_pre_step() {
    // 按 @deepseek-ai/dsh-agent 的 Events['agent/pre-step']（{ agent, messages, turn, step }）
    // 以及旧版 ref/adapters/dsh/src/index.ts 与 plugin.test.ts 中对 agent/pre-step 的挂接：
    // step == 1 为一轮刚开始（TurnStart），step >= 2 为同一轮内再次调模型前（BeforeModel）。
    let step1 = json!({
        "hook": "turn-start",
        "dsh_event": "agent/pre-step",
        "session_id": "session-pre",
        "cwd": "/work",
        "turn": 1,
        "step": 1
    });
    let ev1 = Dsh
        .parse(Some("turn-start"), &step1)
        .expect("parse ok")
        .expect("turn start");
    assert_eq!(ev1.moment, Moment::TurnStart);
    assert_eq!(ev1.session.as_deref(), Some("session-pre"));
    assert_eq!(ev1.cwd.as_deref(), Some(Path::new("/work")));

    let step2 = json!({
        "hook": "before-model",
        "dsh_event": "agent/pre-step",
        "session_id": "session-pre",
        "cwd": "/work",
        "turn": 1,
        "step": 2
    });
    let ev2 = Dsh
        .parse(Some("before-model"), &step2)
        .expect("parse ok")
        .expect("before model");
    assert_eq!(ev2.moment, Moment::BeforeModel);

    // 直接使用原生事件名 `agent/pre-step` 时按 step 自动区分 TurnStart / BeforeModel。
    assert_eq!(
        Dsh.parse(
            Some("agent/pre-step"),
            &json!({"session_id": "s", "step": 1})
        )
        .unwrap()
        .unwrap()
        .moment,
        Moment::TurnStart
    );
    assert_eq!(
        Dsh.parse(
            Some("agent/pre-step"),
            &json!({"session_id": "s", "step": 3})
        )
        .unwrap()
        .unwrap()
        .moment,
        Moment::BeforeModel
    );
}

// ---------------------------------------------------------------------------
// 5. parse: turn-end (`agent/turn-stopping` & `turn/end`) + ignored/invalid
// ---------------------------------------------------------------------------

#[test]
fn parse_turn_end_settled_and_continued_variants() {
    // 1) 正常收尾且无后台任务：按 @deepseek-ai/dsh-agent Events['agent/turn-stopping']
    //    及旧版 ref/adapters/dsh/src/index.ts。
    let settled = Dsh
        .parse(
            Some("turn-end"),
            &json!({
                "hook": "turn-end",
                "dsh_event": "agent/turn-stopping",
                "session_id": "s-turn",
                "cwd": "/work",
                "turn": 2,
                "stop_reason": "completed",
                "active_jobs": 0,
                "active_subagents": 0,
                "continued": false
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(settled.moment, Moment::TurnEnd);
    assert_eq!(
        settled.turn_end.unwrap(),
        aigit_agent::contract::TurnEnd {
            settled: Some(true),
            can_continue: true,
            continued: false,
        }
    );

    // 2) 同一轮已被 steer 续跑过、但仍有后台 bash 任务在跑：settled=false, continued=true。
    let bg_running = Dsh
        .parse(
            Some("agent/turn-stopping"),
            &json!({
                "session_id": "s-turn",
                "cwd": "/work",
                "stop_reason": "completed",
                "active_jobs": 1,
                "active_subagents": 0,
                "continued": true
            }),
        )
        .unwrap()
        .unwrap()
        .turn_end
        .unwrap();
    assert_eq!(bg_running.settled, Some(false));
    assert!(bg_running.continued);
    assert!(bg_running.can_continue);

    // 3) 被用户打断或模型报错结束：按 @deepseek-ai/dsh-session types.d.ts（TurnEndReasonMap:
    //    `{ kind: "aborted", reason: { kind: "user" } }` / `{ kind: "error", error: ... }`）。
    for reason in [
        json!({"kind": "aborted", "reason": {"kind": "user"}}),
        json!({"kind": "error", "error": {"code": "RATE_LIMIT", "message": "429"}}),
        json!("max-tokens"),
    ] {
        let cut_short = Dsh
            .parse(
                Some("turn/end"),
                &json!({
                    "session_id": "s-turn",
                    "stop_reason": reason
                }),
            )
            .unwrap()
            .unwrap()
            .turn_end
            .unwrap();
        assert_eq!(
            cut_short.settled,
            Some(false),
            "reason {reason} must not be settled"
        );
        assert!(!cut_short.can_continue);
    }

    // 缺少任一活动状态计数时报告未知。
    let unknown = Dsh
        .parse(Some("turn-end"), &json!({"stop_reason": "completed"}))
        .unwrap()
        .unwrap();
    assert_eq!(unknown.turn_end.unwrap().settled, None);

    let incomplete_activity = Dsh
        .parse(
            Some("turn-end"),
            &json!({
                "stop_reason": "completed",
                "active_jobs": 0
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(incomplete_activity.turn_end.unwrap().settled, None);
}

#[test]
fn parse_ignores_unrelated_hooks_and_rejects_bad_inputs() {
    for unrelated in [
        "agent/status",
        "agent/disposed",
        "tools/change",
        "session/event",
    ] {
        assert_eq!(
            Dsh.parse(Some(unrelated), &json!({"session_id": "s"}))
                .expect("unrelated hook should be Ok(None)"),
            None
        );
    }

    // 非对象、缺少 hook 名、命令行与载荷 hook 冲突、工具调用缺少 tool_name、字段类型不对均返回 Err。
    assert!(
        Dsh.parse(Some("session-start"), &json!(["not-an-object"]))
            .is_err()
    );
    assert!(Dsh.parse(None, &json!({"session_id": "s"})).is_err());
    assert!(
        Dsh.parse(
            Some("before-tool"),
            &json!({"hook": "turn-end", "tool_name": "read"}),
        )
        .is_err()
    );
    assert!(
        Dsh.parse(Some("before-tool"), &json!({"session_id": "s"}))
            .is_err()
    );
    assert!(
        Dsh.parse(
            Some("before-tool"),
            &json!({"tool_name": "read", "tool_input": "not-an-object"}),
        )
        .is_err()
    );
    assert!(
        Dsh.parse(
            Some("turn-end"),
            &json!({"session_id": "s", "continued": "yes"}),
        )
        .is_err()
    );
}
