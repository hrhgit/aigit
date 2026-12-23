//! Four-host normalization, rendering positive/negative replay, and
//! same-facts decision parity across Claude Code, Codex, agy, and dsh.

use crate::common;

use aigit_agent::contract::{CONTRACT_VERSION, HookInput, Host, Output, Reply, WakeWitness};
use aigit_host_agy::Agy;
use aigit_host_claude::Claude;
use aigit_host_codex::Codex;
use aigit_host_dsh::Dsh;
use common::replay::decide;
use common::{Scene, tell, undelivered};
use serde_json::{Value, json};
use std::path::Path;

#[test]
fn four_hosts_normalize_session_and_wake_facts() {
    let claude_start = Claude
        .parse(
            Some("SessionStart"),
            &json!({"hook_event_name": "SessionStart", "session_id": "s1", "source": " resume "}),
        )
        .unwrap()
        .unwrap();
    let ci = Claude.normalize(&claude_start);
    assert_eq!(ci.version, CONTRACT_VERSION);
    assert_eq!(ci.event.raw, Value::Null);
    assert_eq!(ci.session_source.as_deref(), Some("resume"));
    assert!(ci.before_model);
    assert!(ci.replies.context && !ci.replies.deny && !ci.replies.continue_turn);

    let codex_start = Codex
        .parse(
            Some("SessionStart"),
            &json!({
                "hook_event_name": "SessionStart",
                "session_id": "s2",
                "source": "startup",
                "transcript_path": "/cx/home/sessions/2026/r.jsonl"
            }),
        )
        .unwrap()
        .unwrap();
    let xi = Codex.normalize(&codex_start);
    assert_eq!(xi.event.raw, Value::Null);
    assert_eq!(xi.session_source.as_deref(), Some("startup"));
    assert!(!xi.before_model);
    assert_eq!(
        xi.wake_witness,
        WakeWitness::Address {
            address: "/cx/home".into()
        }
    );

    let agy_start = Agy
        .parse(
            Some("SessionStart"),
            &json!({
                "hookEventName": "SessionStart",
                "conversationId": "c1",
                "artifactDirectoryPath": "/ide-data/brain/c1"
            }),
        )
        .unwrap()
        .unwrap();
    let ai = Agy.normalize(&agy_start);
    assert_eq!(ai.event.raw, Value::Null);
    assert_eq!(ai.session_source, None);
    assert!(ai.before_model);
    assert_eq!(
        ai.wake_witness,
        WakeWitness::Deferred {
            hint: Some("/ide-data".into())
        }
    );

    let dsh_compact = Dsh
        .parse(
            Some("compaction/end"),
            &json!({"session_id": "d1", "aigit_wake": {"port": 41234, "token": "tok"}}),
        )
        .unwrap()
        .unwrap();
    let di = Dsh.normalize(&dsh_compact);
    assert_eq!(di.event.raw, Value::Null);
    assert_eq!(di.session_source.as_deref(), Some("compact"));
    assert!(di.before_model);
    assert!(matches!(di.wake_witness, WakeWitness::Address { .. }));

    let encoded = serde_json::to_value(&xi).unwrap();
    let decoded: HookInput = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, xi);
}

#[test]
fn four_hosts_normalize_tool_and_turn_reply_capabilities() {
    let claude_bash = Claude
        .parse(
            Some("PreToolUse"),
            &json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "ls"}}),
        )
        .unwrap()
        .unwrap();
    let cb = Claude.normalize(&claude_bash);
    assert!(cb.foreground_hold);
    assert!(cb.replies.deny && cb.replies.context && !cb.replies.continue_turn);

    let agy_after = Agy
        .parse(
            Some("PostToolUse"),
            &json!({"hookEventName": "PostToolUse", "conversationId": "c1", "toolCall": {"name": "edit_file", "args": {"Path": "a.rs"}}}),
        )
        .unwrap()
        .unwrap();
    let aa = Agy.normalize(&agy_after);
    assert!(!aa.foreground_hold);
    assert!(!aa.replies.context && !aa.replies.deny && !aa.replies.continue_turn);

    let codex_int = Codex
        .parse(
            Some("Interrupt"),
            &json!({"hook_event_name": "Interrupt", "session_id": "s2"}),
        )
        .unwrap()
        .unwrap();
    assert!(!Codex.normalize(&codex_int).replies.continue_turn);
}

#[test]
fn four_hosts_rendering_positive_and_negative_replay() {
    let hosts: [(&dyn Host, &str, Value, Value, Value); 4] = [
        (
            &Claude,
            "claude",
            json!({"hook_event_name": "SessionStart", "session_id": "s1"}),
            json!({"hook_event_name": "PreToolUse", "tool_name": "Write", "tool_input": {"file_path": "f.txt"}}),
            json!({"hook_event_name": "Stop", "session_id": "s1", "background_tasks": []}),
        ),
        (
            &Codex,
            "codex",
            json!({"hook_event_name": "SessionStart", "session_id": "s1"}),
            json!({"hook_event_name": "PreToolUse", "tool_name": "Write", "tool_input": {"file_path": "f.txt"}}),
            json!({"hook_event_name": "Stop", "session_id": "s1", "background_tasks": []}),
        ),
        (
            &Agy,
            "agy",
            json!({"hookEventName": "SessionStart", "conversationId": "s1"}),
            json!({"hookEventName": "PreToolUse", "conversationId": "s1", "toolCall": {"name": "write_file", "args": {"Path": "f.txt"}}}),
            json!({"hookEventName": "Stop", "conversationId": "s1", "terminationReason": "NO_TOOL_CALL", "fullyIdle": true}),
        ),
        (
            &Dsh,
            "dsh",
            json!({"hook": "agent/created", "session_id": "s1"}),
            json!({"hook": "tools/pre-execute", "tool_name": "write", "tool_input": {"file_path": "f.txt"}}),
            json!({"hook": "agent/turn-stopping", "dsh_event": "agent/turn-stopping", "session_id": "s1", "stop_reason": "completed", "active_jobs": 0, "active_subagents": 0}),
        ),
    ];

    for (host, label, start_raw, pre_raw, stop_raw) in hosts {
        let ev_start = host.parse(None, &start_raw).unwrap().unwrap();
        let ev_pre = host.parse(None, &pre_raw).unwrap().unwrap();
        let ev_stop = host.parse(None, &stop_raw).unwrap().unwrap();

        let ctx_out = host.render(
            &ev_start,
            &Reply::Context {
                text: "hello".into(),
            },
        );
        assert!(ctx_out.stdout.contains("hello"), "{label}: {ctx_out:?}");
        let deny_out = host.render(
            &ev_pre,
            &Reply::Deny {
                reason: "stop".into(),
            },
        );
        assert!(deny_out.stdout.contains("stop"), "{label}: {deny_out:?}");
        let cont_out = host.render(
            &ev_stop,
            &Reply::Continue {
                reason: "keep".into(),
            },
        );
        assert!(cont_out.stdout.contains("keep"), "{label}: {cont_out:?}");

        let expected_noop = if label == "agy" {
            Output::json(&json!({}))
        } else {
            Output::quiet()
        };
        assert_eq!(
            host.render(
                &ev_start,
                &Reply::Continue {
                    reason: "bad".into()
                }
            ),
            expected_noop,
            "{label} unsupported Continue on SessionStart"
        );
        assert_eq!(
            host.render(&ev_stop, &Reply::Context { text: "bad".into() }),
            expected_noop,
            "{label} unsupported Context on TurnEnd"
        );
        assert_eq!(
            host.render(
                &ev_start,
                &Reply::Context {
                    text: "  \t ".into()
                }
            ),
            expected_noop,
            "{label} blank Context"
        );
    }
}

struct HostFixture {
    host: &'static dyn Host,
    label: &'static str,
    after_tool_carries_context: bool,
    start: fn(&Path) -> Value,
    after_edit: fn(&Path) -> Value,
    before_model: Option<fn(&Path) -> Value>,
    stop_no_continue: fn(&Path) -> Value,
    stop_complete: fn(&Path) -> Value,
}

fn four_host_fixtures() -> [HostFixture; 4] {
    [
        HostFixture {
            host: &Claude,
            label: "claude",
            after_tool_carries_context: true,
            start: |d| json!({"hook_event_name": "SessionStart", "session_id": "s1", "cwd": d, "source": "startup"}),
            after_edit: |d| json!({"hook_event_name": "PostToolUse", "session_id": "s1", "cwd": d, "tool_name": "Edit", "tool_input": {"file_path": d.join("f.txt")}, "tool_response": {"success": true}}),
            before_model: None,
            stop_no_continue: |d| json!({"hook_event_name": "StopFailure", "session_id": "s1", "cwd": d}),
            stop_complete: |d| json!({"hook_event_name": "Stop", "session_id": "s1", "cwd": d, "background_tasks": [], "stop_hook_active": false}),
        },
        HostFixture {
            host: &Codex,
            label: "codex",
            after_tool_carries_context: true,
            start: |d| json!({"hook_event_name": "SessionStart", "session_id": "s1", "cwd": d, "source": "startup"}),
            after_edit: |d| json!({"hook_event_name": "PostToolUse", "session_id": "s1", "cwd": d, "tool_name": "Edit", "tool_input": {"file_path": d.join("f.txt")}, "tool_response": {"success": true}}),
            before_model: None,
            stop_no_continue: |d| json!({"hook_event_name": "Interrupt", "session_id": "s1", "cwd": d}),
            stop_complete: |d| json!({"hook_event_name": "Stop", "session_id": "s1", "cwd": d, "background_tasks": [], "stop_hook_active": false}),
        },
        HostFixture {
            host: &Agy,
            label: "agy",
            after_tool_carries_context: false,
            start: |d| json!({"hookEventName": "SessionStart", "conversationId": "s1", "rootConversationId": "s1", "cwd": d}),
            after_edit: |d| json!({"hookEventName": "PostToolUse", "conversationId": "s1", "rootConversationId": "s1", "cwd": d, "toolCall": {"id": "e1", "name": "edit_file", "args": {"Path": d.join("f.txt")}}, "result": "ok", "error": ""}),
            before_model: Some(
                |d| json!({"hookEventName": "PreInvocation", "conversationId": "s1", "rootConversationId": "s1", "cwd": d, "invocationNum": 2}),
            ),
            stop_no_continue: |d| json!({"hookEventName": "Stop", "conversationId": "s1", "rootConversationId": "s1", "cwd": d, "terminationReason": "ERROR", "fullyIdle": true, "error": "abort"}),
            stop_complete: |d| json!({"hookEventName": "Stop", "conversationId": "s1", "rootConversationId": "s1", "cwd": d, "terminationReason": "NO_TOOL_CALL", "fullyIdle": true, "error": "", "continuationActive": false}),
        },
        HostFixture {
            host: &Dsh,
            label: "dsh",
            after_tool_carries_context: true,
            start: |d| json!({"hook": "agent/created", "session_id": "s1", "cwd": d, "source": "startup"}),
            after_edit: |d| json!({"hook": "tools/post-execute", "session_id": "s1", "cwd": d, "tool_name": "edit", "tool_input": {"file_path": d.join("f.txt")}, "tool_result": {"is_error": false}}),
            before_model: None,
            stop_no_continue: |d| json!({"hook": "turn/end", "dsh_event": "turn/end", "session_id": "s1", "cwd": d, "stop_reason": "completed", "active_jobs": 0, "active_subagents": 0}),
            stop_complete: |d| json!({"hook": "agent/turn-stopping", "dsh_event": "agent/turn-stopping", "session_id": "s1", "cwd": d, "stop_reason": "completed", "active_jobs": 0, "active_subagents": 0, "continued": false}),
        },
    ]
}

fn verify_host_parity(f: &HostFixture) {
    // Run the reference decision and the installed hook in independent repositories.
    // A receipt in one must never consume the other one's pending word.
    let reference = Scene::new(&format!("parity-ref-{}", f.label), &["a"]);
    let binary = Scene::new(&format!("parity-bin-{}", f.label), &["a"]);
    let scenes = [&reference, &binary];
    let replay_one = |payload: fn(&Path) -> Value| {
        let event = f
            .host
            .parse(None, &payload(&reference.dir("a")))
            .unwrap()
            .unwrap();
        let reply = decide(f.host, &event);
        let expected = f.host.render(&event, &reply);
        let out = binary.host_hook(f.label, &event.hook_name, &payload(&binary.dir("a")));
        assert!(out.status.success(), "{}: {out:?}", f.label);
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(stdout, expected.stdout, "{} {}", f.label, event.hook_name);
        (reply, stdout)
    };

    // 1. SessionStart produces Context reminder across all 4 hosts.
    let (start_reply, start_out) = replay_one(f.start);
    assert!(matches!(start_reply, Reply::Context { .. }), "{}", f.label);
    assert!(!start_out.trim().is_empty(), "{}", f.label);

    // 2. Note on f.txt + edit f.txt: delivered immediately when AfterTool supports Context,
    //    or deferred to BeforeModel when AfterTool cannot carry Context (agy).
    let content = format!("one\nfrom {}\nthree\n", f.label);
    for scene in scenes {
        tell(
            scene,
            "a",
            &[
                "--key",
                "n1",
                "--path",
                "f.txt",
                "--to-responsible",
                "--text",
                "aigit-test：留意 f",
            ],
        );
        scene.write("a", "f.txt", &content);
    }
    let (after_reply, after_out) = replay_one(f.after_edit);
    if f.after_tool_carries_context {
        assert!(
            matches!(after_reply, Reply::Context { ref text } if text.contains("留意 f")),
            "{}: {after_reply:?}",
            f.label
        );
        assert!(after_out.contains("留意 f"), "{}: {after_out:?}", f.label);
    } else {
        assert_eq!(after_reply, Reply::Nothing, "{}", f.label);
        let (bm_reply, bm_out) = replay_one(f.before_model.unwrap());
        assert!(
            matches!(bm_reply, Reply::Context { ref text } if text.contains("留意 f")),
            "{}: {bm_reply:?}",
            f.label
        );
        assert!(bm_out.contains("留意 f"), "{}: {bm_out:?}", f.label);
    }

    // 3. Todo at non-continuable/failed TurnEnd stays undelivered; continuable TurnEnd hands it over.
    for scene in scenes {
        assert!(undelivered(scene, "a").is_empty(), "{}", f.label);
        tell(
            scene,
            "a",
            &[
                "--key",
                "t1",
                "--todo",
                "--to-responsible",
                "--text",
                "aigit-test：收尾待办",
            ],
        );
    }
    let (no_cont_reply, _) = replay_one(f.stop_no_continue);
    assert_eq!(no_cont_reply, Reply::Nothing, "{}", f.label);
    for scene in scenes {
        assert_eq!(undelivered(scene, "a").len(), 1, "{}", f.label);
    }

    let (cont_reply, cont_out) = replay_one(f.stop_complete);
    assert!(
        matches!(cont_reply, Reply::Continue { ref reason } if reason.contains("收尾待办")),
        "{}: {cont_reply:?}",
        f.label
    );
    assert!(cont_out.contains("收尾待办"), "{}: {cont_out:?}", f.label);

    // 4. All 4 hosts land the exact same edit to main.
    for scene in scenes {
        assert!(undelivered(scene, "a").is_empty(), "{}", f.label);
        scene.settle();
        assert_eq!(
            scene.on_main("f.txt").as_deref(),
            Some(content.as_str()),
            "{}",
            f.label
        );
    }
}

#[test]
fn four_hosts_same_facts_yield_consistent_decisions_and_capability_deferral() {
    for f in four_host_fixtures() {
        verify_host_parity(&f);
    }
}
