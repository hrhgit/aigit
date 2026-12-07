use aigit_agent::{
    contract::{HookEvent, Host, Moment, Reply, Tool, TurnEnd},
    hosts::agy::Agy,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let ws_tmp = PathBuf::from("/dev/shm/aigit-agent-ws/tmp-agy");
                if Path::new("/dev/shm/aigit-agent-ws").exists() {
                    ws_tmp
                } else {
                    std::env::temp_dir()
                }
            });
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!(
            "aigit-agent-agy-{}-{label}-{n}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn parse_session_start_and_workspace_fallback() {
    let host = Agy;

    // 按 Antigravity 官方文档 docs/hooks.md "SessionStart" 输入样例
    let payload = json!({
        "hookEventName": "SessionStart",
        "cwd": "/workspace/project",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "workspacePaths": ["/workspace/project"],
        "transcriptPath": "~/.gemini/antigravity/brain/ec33ebf9-0cba-4100-8142-c61503f6c587/.system_generated/logs/transcript.jsonl",
        "artifactDirectoryPath": "~/.gemini/antigravity/brain/ec33ebf9-0cba-4100-8142-c61503f6c587",
        "modelName": "gemini-3.6-flash-medium"
    });
    let ev = host
        .parse(Some("SessionStart"), &payload)
        .unwrap()
        .expect("SessionStart event");
    assert_eq!(ev.host, "agy");
    assert_eq!(ev.moment, Moment::SessionStart);
    assert_eq!(
        ev.session.as_deref(),
        Some("ec33ebf9-0cba-4100-8142-c61503f6c587")
    );
    assert_eq!(ev.cwd.as_deref(), Some(Path::new("/workspace/project")));
    assert_eq!(ev.session_source(), None);
    assert_eq!(ev.tool, None);
    assert_eq!(ev.turn_end, None);
    assert_eq!(ev.raw, payload);

    let sourced = host
        .parse(
            Some("SessionStart"),
            &json!({"hookEventName": "SessionStart", "source": "startup"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(sourced.session_source(), Some("startup"));

    // 按内置技能文档 agy-customizations/docs/hooks.md "SessionStart Contract"
    // 及旧版 ref/crates/aigit-client/src/adapters/hosts/agy.rs `event_dir`：无 cwd 时回退到 workspacePaths[0]
    let no_cwd = json!({
        "hookEventName": "SessionStart",
        "conversationId": "conv-fallback",
        "workspacePaths": ["/workspace/from-list", "/workspace/secondary"],
        "modelName": "auto"
    });
    let ev_fallback = host.parse(None, &no_cwd).unwrap().unwrap();
    assert_eq!(
        ev_fallback.cwd.as_deref(),
        Some(Path::new("/workspace/from-list"))
    );
}

#[test]
fn parse_subagent_identity_from_root_conversation() {
    let child = Agy
        .parse(
            Some("SessionStart"),
            &json!({
                "hookEventName": "SessionStart",
                "conversationId": "child-conversation",
                "rootConversationId": "root-conversation"
            }),
        )
        .unwrap()
        .unwrap();

    assert_eq!(child.session.as_deref(), Some("child-conversation"));
    assert_eq!(
        child.subagent.as_ref().unwrap().id.as_deref(),
        Some("child-conversation")
    );

    let root = Agy
        .parse(
            Some("SessionStart"),
            &json!({
                "hookEventName": "SessionStart",
                "conversationId": "root-conversation",
                "rootConversationId": "root-conversation"
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(root.subagent, None);
}

#[test]
fn parse_pre_invocation() {
    let host = Agy;

    // 按旧版 ref/crates/aigit-client/src/adapters/tests/unified_pipeline.rs 首轮 PreInvocation(0) 样例
    let first = json!({
        "hookEventName": "PreInvocation",
        "invocationNum": 0,
        "conversationId": "conv-1",
        "cwd": "/workspace/project",
        "lastUserInput": "<USER_REQUEST>\nFix parser\n</USER_REQUEST>"
    });
    let ev0 = host.parse(None, &first).unwrap().unwrap();
    assert_eq!(ev0.moment, Moment::BeforeModel);
    assert_eq!(ev0.session.as_deref(), Some("conv-1"));
    assert_eq!(ev0.cwd.as_deref(), Some(Path::new("/workspace/project")));
    assert_eq!(ev0.tool, None);
    assert_eq!(ev0.turn_end, None);

    // 按 Antigravity 官方文档 docs/hooks.md "PreInvocation" 样例（工具后再次调模型）
    let later = json!({
        "invocationNum": 3,
        "initialNumSteps": 10,
        "hookEventName": "PreInvocation",
        "cwd": "/workspace/project",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "workspacePaths": ["/workspace/project"],
        "modelName": "gemini-3.6-flash-medium",
        "lastUserInput": "Fix the failing unit test"
    });
    let ev3 = host.parse(Some("PreInvocation"), &later).unwrap().unwrap();
    assert_eq!(ev3.moment, Moment::BeforeModel);
}

#[test]
fn parse_pre_tool_use_edit_readonly_shell_and_background() {
    let host = Agy;

    // 1. 当前编辑工具 edit_file / write_file（按 docs/hooks.md "Supported tools"）
    let edit_payload = json!({
        "hookEventName": "PreToolUse",
        "cwd": "/workspace/project",
        "conversationId": "conv-edit",
        "stepIdx": 4,
        "toolCall": {
            "id": "toolu_edit_1",
            "name": "edit_file",
            "args": {
                "Path": "src/lib.rs",
                "Target": "old",
                "Replacement": "new"
            }
        }
    });
    let edit_ev = host.parse(None, &edit_payload).unwrap().unwrap();
    assert_eq!(edit_ev.moment, Moment::BeforeTool);
    assert_eq!(
        edit_ev.tool,
        Some(Tool {
            name: "edit_file".into(),
            id: Some("toolu_edit_1".into()),
            writes: Some(vec![PathBuf::from("src/lib.rs")]),
            command: None,
            ok: None,
            background: false,
        })
    );

    // 2. 旧版/历史编辑工具名与参数键 TargetFile / file_path / path / multi_edit_file
    // （按旧版 ref/crates/aigit-client/src/adapters/hosts/agy.rs `is_edit_tool` 与 `edit_tool_paths`）
    for (tool_name, args, expected_paths) in [
        (
            "write_file",
            json!({"Path": "/workspace/project/new.rs", "Content": "fn a() {}\n"}),
            vec!["/workspace/project/new.rs"],
        ),
        (
            "write_to_file",
            json!({"TargetFile": "a.txt", "CodeContent": "hi"}),
            vec!["a.txt"],
        ),
        (
            "replace_file_content",
            json!({"TargetFile": "b.txt"}),
            vec!["b.txt"],
        ),
        (
            "multi_replace_file_content",
            json!({"file_path": "c.txt"}),
            vec!["c.txt"],
        ),
        (
            "delete_file",
            json!({"path": "obsolete.rs"}),
            vec!["obsolete.rs"],
        ),
        (
            "multi_edit_file",
            json!({"Edits": [{"Path": "src/a.rs"}, {"Path": "src/b.rs"}, {"Path": "src/a.rs"}]}),
            vec!["src/a.rs", "src/b.rs"],
        ),
    ] {
        let p = json!({
            "hookEventName": "PreToolUse",
            "conversationId": "conv-edit",
            "toolCall": { "id": "t-w", "name": tool_name, "args": args }
        });
        let ev = host.parse(None, &p).unwrap().unwrap();
        let expected: Vec<PathBuf> = expected_paths.into_iter().map(PathBuf::from).collect();
        assert_eq!(
            ev.tool.unwrap().writes,
            Some(expected),
            "unexpected writes for {tool_name}"
        );
    }

    // 3. 只读与搜索工具（按 docs/hooks.md "Supported tools" 与旧版 tests/unified_pipeline.rs）
    for (tool_name, args) in [
        ("read_file", json!({"Path": "src.rs"})),
        ("search_web", json!({"query": "antigravity hooks"})),
        ("manage_task", json!({"Action": "status", "TaskId": "bg-1"})),
    ] {
        let p = json!({
            "hookEventName": "PreToolUse",
            "conversationId": "conv-1",
            "toolCall": { "id": "t1", "name": tool_name, "args": args }
        });
        let ev = host.parse(None, &p).unwrap().unwrap();
        let tool = ev.tool.unwrap();
        assert_eq!(tool.writes, Some(vec![]), "{tool_name} should not write");
        assert_eq!(tool.command, None);
        assert_eq!(tool.ok, None);
    }

    // 4. Shell 工具 run_command（按 docs/hooks.md "PreToolUse" 输入样例）
    let shell_payload = json!({
        "toolCall": {
            "id": "toolu_01",
            "name": "run_command",
            "args": {
                "CommandLine": "npm test",
                "WaitMsBeforeAsync": 5000
            }
        },
        "stepIdx": 19,
        "hookEventName": "PreToolUse",
        "cwd": "/workspace/project",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "workspacePaths": ["/workspace/project"],
        "modelName": "gemini-3.6-flash-medium"
    });
    let shell_ev = host.parse(None, &shell_payload).unwrap().unwrap();
    assert_eq!(
        shell_ev.tool,
        Some(Tool {
            name: "run_command".into(),
            id: Some("toolu_01".into()),
            writes: None,
            command: Some("npm test".into()),
            ok: None,
            background: false,
        })
    );

    // 5. 后台工具：run_command(IsDaemon=true) 与 invoke_subagent（按 docs/hooks.md "Supported tools"）
    let daemon_payload = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "conv-bg",
        "toolCall": {
            "id": "toolu_bg",
            "name": "run_command",
            "args": {
                "CommandLine": "npm run dev",
                "WaitMsBeforeAsync": 500,
                "IsDaemon": true
            }
        }
    });
    let daemon_tool = host
        .parse(None, &daemon_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert!(daemon_tool.background);
    assert_eq!(daemon_tool.command.as_deref(), Some("npm run dev"));
    assert_eq!(daemon_tool.writes, None);

    let subagent_payload = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "conv-bg",
        "toolCall": {
            "id": "toolu_sub",
            "name": "invoke_subagent",
            "args": { "TypeName": "research", "Role": "Reader", "Prompt": "inspect" }
        }
    });
    let subagent_tool = host
        .parse(None, &subagent_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert!(subagent_tool.background);
    assert_eq!(subagent_tool.writes, None);

    // 6. 认不出的外部 MCP 工具（按 docs/hooks.md "call_mcp_tool"）
    let mcp_payload = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "conv-mcp",
        "toolCall": {
            "id": "toolu_mcp",
            "name": "call_mcp_tool",
            "args": { "ServerName": "db", "ToolName": "query", "Arguments": {} }
        }
    });
    let mcp_tool = host
        .parse(None, &mcp_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(mcp_tool.writes, None);
    assert!(!mcp_tool.background);
}

#[test]
fn parse_post_tool_use_success_failure_and_background_result() {
    let host = Agy;

    // 1. 成功执行的 run_command（按旧版 ref/crates/aigit-client/src/adapters/tests/unified_pipeline.rs）
    let ok_payload = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "conv-2",
        "cwd": "/workspace/project",
        "toolCall": {
            "id": "p1",
            "name": "run_command",
            "args": { "CommandLine": "cargo test" }
        },
        "error": "",
        "result": "Command exited with code 0"
    });
    let ok_ev = host.parse(None, &ok_payload).unwrap().unwrap();
    assert_eq!(ok_ev.moment, Moment::AfterTool);
    assert_eq!(
        ok_ev.tool,
        Some(Tool {
            name: "run_command".into(),
            id: Some("p1".into()),
            writes: None,
            command: Some("cargo test".into()),
            ok: Some(true),
            background: false,
        })
    );

    // 2. 失败的 run_command（按 docs/hooks.md "PostToolUse" 样例）
    let err_payload = json!({
        "toolCall": {
            "id": "toolu_01",
            "name": "run_command",
            "args": {
                "CommandLine": "npm test",
                "WaitMsBeforeAsync": 5000
            }
        },
        "stepIdx": 5,
        "error": "exit status 1",
        "hookEventName": "PostToolUse",
        "cwd": "/workspace/project",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "workspacePaths": ["/workspace/project"],
        "modelName": "gemini-3.6-flash-medium"
    });
    let err_tool = host
        .parse(None, &err_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(err_tool.ok, Some(false));
    assert_eq!(err_tool.command.as_deref(), Some("npm test"));

    // 3. 非字符串 error（对象或布尔真）也按失败处理（按旧版 tests/unified_pipeline.rs）
    for bad_err in [json!({"message": "exit 1"}), json!(true)] {
        let p = json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-2",
            "toolCall": { "id": "p3", "name": "run_command", "args": { "CommandLine": "cargo test" } },
            "error": bad_err
        });
        assert_eq!(
            host.parse(None, &p).unwrap().unwrap().tool.unwrap().ok,
            Some(false)
        );
    }

    // 4. agy 1.5.23+ PostToolUse 带 result 字段（按 agy changelog 1.5.23：补上 PostToolUse result 字段）
    let bg_result_payload = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "conv-3",
        "toolCall": {
            "id": "p4",
            "name": "run_command",
            "args": { "CommandLine": "cargo test", "WaitMsBeforeAsync": 500 }
        },
        "error": "",
        "result": "Command is still running in the background as task bg-42."
    });
    let bg_tool = host
        .parse(None, &bg_result_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert!(bg_tool.background);
    assert_eq!(bg_tool.ok, None);
}

#[test]
fn parse_stop_settled_and_continued() {
    let host = Agy;

    // 1. 后台命令仍在跑时的中间 Stop（按旧版 ref/crates/aigit-client/src/adapters/tests/agy_stop.rs 实测捕获样例）
    let waiting_bg = json!({
        "continuationActive": false,
        "conversationId": "bf0ba1fb-0c22-4a19-b6b3-46c51dc177e9",
        "error": "",
        "executionNum": 0,
        "fullyIdle": false,
        "hookEventName": "Stop",
        "modelName": "gemini-4-hydrogen-low",
        "terminationReason": "NO_TOOL_CALL"
    });
    let ev_bg = host.parse(None, &waiting_bg).unwrap().unwrap();
    assert_eq!(ev_bg.moment, Moment::TurnEnd);
    assert_eq!(
        ev_bg.turn_end,
        Some(TurnEnd {
            settled: Some(false),
            can_continue: true,
            continued: false,
        })
    );

    // 2. 全部后台任务完成后的最终 Stop（按 docs/hooks.md "Stop" 样例及旧版 tests/agy_stop.rs）
    let final_idle = json!({
        "executionNum": 0,
        "terminationReason": "NO_TOOL_CALL",
        "error": "",
        "fullyIdle": true,
        "continuationActive": false,
        "hookEventName": "Stop",
        "cwd": "/workspace/project",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "workspacePaths": ["/workspace/project"],
        "modelName": "gemini-3.6-flash-medium"
    });
    let ev_idle = host.parse(None, &final_idle).unwrap().unwrap();
    assert_eq!(
        ev_idle.turn_end,
        Some(TurnEnd {
            settled: Some(true),
            can_continue: true,
            continued: false,
        })
    );

    // 3. Stop hook 触发续行后的回合结束（按内置技能文档 agy-customizations/docs/hooks.md "Stop Contract"）
    let continued_stop = json!({
        "executionNum": 1,
        "terminationReason": "NO_TOOL_CALL",
        "error": "",
        "fullyIdle": true,
        "continuationActive": true,
        "hookEventName": "Stop",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587"
    });
    let ev_cont = host.parse(None, &continued_stop).unwrap().unwrap();
    assert_eq!(
        ev_cont.turn_end,
        Some(TurnEnd {
            settled: Some(true),
            can_continue: true,
            continued: true,
        })
    );

    // 4. 异常或被打断的 terminationReason / 非空 error 不算 settled（按 docs/hooks.md 与旧版 tests/agy_stop.rs）
    for reason in [
        "ERROR",
        "USER_CANCELED",
        "MAX_INVOCATIONS",
        "MAX_FORCED_INVOCATIONS",
        "MAX_TOKEN_BUDGET_EXCEEDED",
        "TERMINAL_STEP_TYPE",
        "TERMINAL_CUSTOM_HOOK",
        "INJECTED_RESPONSE",
    ] {
        let p = json!({
            "hookEventName": "Stop",
            "fullyIdle": true,
            "error": "",
            "terminationReason": reason
        });
        let te = host.parse(None, &p).unwrap().unwrap().turn_end.unwrap();
        assert_eq!(te.settled, Some(false), "{reason} should not be settled");
    }

    let with_err = json!({
        "hookEventName": "Stop",
        "fullyIdle": true,
        "terminationReason": "NO_TOOL_CALL",
        "error": "upstream error"
    });
    assert_eq!(
        host.parse(None, &with_err)
            .unwrap()
            .unwrap()
            .turn_end
            .unwrap()
            .settled,
        Some(false)
    );

    // 缺少正常结束原因时，即使其余字段看起来空闲也只能报告未知。
    let missing_reason = host
        .parse(
            None,
            &json!({"hookEventName": "Stop", "fullyIdle": true, "error": ""}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(missing_reason.turn_end.unwrap().settled, None);

    let missing_idle = host
        .parse(
            None,
            &json!({
                "hookEventName": "Stop",
                "terminationReason": "NO_TOOL_CALL",
                "error": ""
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(missing_idle.turn_end.unwrap().settled, None);
}

#[test]
fn parse_unrelated_hook_and_invalid_inputs() {
    let host = Agy;

    // 按 docs/hooks.md "PostInvocation"：不相干的 hook 返回 Ok(None)
    let post_inv = json!({
        "hookEventName": "PostInvocation",
        "invocationNum": 1,
        "initialNumSteps": 4,
        "conversationId": "conv-1"
    });
    assert_eq!(host.parse(None, &post_inv).unwrap(), None);
    assert_eq!(
        host.parse(Some("PostInvocation"), &json!({"conversationId": "conv-1"}))
            .unwrap(),
        None
    );

    // payload 不带 hookEventName 时，可用命令行 hook 名补齐
    let cli_named = json!({
        "conversationId": "conv-legacy",
        "workspacePaths": ["/workspace/project"]
    });
    let ev = host
        .parse(Some("SessionStart"), &cli_named)
        .unwrap()
        .unwrap();
    assert_eq!(ev.moment, Moment::SessionStart);

    // 输入不对返回 Err
    assert!(host.parse(None, &json!(["not", "an", "object"])).is_err());
    assert!(host.parse(None, &json!({"conversationId": "c1"})).is_err());
    assert!(
        host.parse(
            Some("Stop"),
            &json!({"hookEventName": "SessionStart", "conversationId": "c1"})
        )
        .is_err()
    );
    assert!(
        host.parse(None, &json!({"hookEventName": "PreToolUse"}))
            .is_err()
    );
    assert!(
        host.parse(
            None,
            &json!({"hookEventName": "PreToolUse", "toolCall": {"name": ""}})
        )
        .is_err()
    );
    assert!(
        host.parse(
            None,
            &json!({"hookEventName": "Stop", "fullyIdle": "false"})
        )
        .is_err()
    );
    assert!(
        host.parse(
            None,
            &json!({"hookEventName": "Stop", "continuationActive": 1})
        )
        .is_err()
    );
    assert!(
        host.parse(
            None,
            &json!({"hookEventName": "SessionStart", "workspacePaths": "not-array"})
        )
        .is_err()
    );
}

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

#[test]
fn end_to_end_binary_logs_event_and_renders_reply() {
    let tmp = TempDir::new("e2e");
    let log_path = tmp.path().join("events.jsonl");
    let bin = env!("CARGO_BIN_EXE_aigit-agent");

    // 按 docs/hooks.md "PreToolUse" 构造写文件调用样例
    let input = json!({
        "hookEventName": "PreToolUse",
        "cwd": "/workspace/project",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "workspacePaths": ["/workspace/project"],
        "stepIdx": 2,
        "toolCall": {
            "id": "toolu_e2e_1",
            "name": "write_file",
            "args": {
                "Path": "src/main.rs",
                "Content": "fn main() {}\n"
            }
        }
    });

    let reply = Reply::Deny {
        reason: "src/main.rs conflicts with main; merge first.".into(),
    };

    let mut child = Command::new(bin)
        .args(["hook", "agy", "PreToolUse"])
        .env("AIGIT_AGENT_LOG", &log_path)
        .env("AIGIT_AGENT_REPLY", serde_json::to_string(&reply).unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn aigit-agent");

    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&input).unwrap())
        .expect("write payload");

    let output = child.wait_with_output().expect("wait aigit-agent");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());

    let stdout_json: Value = serde_json::from_slice(&output.stdout).expect("valid stdout JSON");
    assert_eq!(
        stdout_json,
        json!({
            "decision": "deny",
            "reason": "src/main.rs conflicts with main; merge first."
        })
    );

    let logged = fs::read_to_string(&log_path).expect("read AIGIT_AGENT_LOG");
    let lines: Vec<&str> = logged.lines().collect();
    assert_eq!(lines.len(), 1);
    let recorded: HookEvent = serde_json::from_str(lines[0]).expect("parse logged HookEvent");
    assert_eq!(recorded.host, "agy");
    assert_eq!(recorded.moment, Moment::BeforeTool);
    assert_eq!(
        recorded.session.as_deref(),
        Some("ec33ebf9-0cba-4100-8142-c61503f6c587")
    );
    assert_eq!(
        recorded.cwd.as_deref(),
        Some(Path::new("/workspace/project"))
    );
    assert_eq!(
        recorded.tool.as_ref().and_then(|t| t.writes.as_ref()),
        Some(&vec![PathBuf::from("src/main.rs")])
    );

    // 再验证不带命令行 hook 名时从 payload.hookEventName 识别 PreInvocation 并输出 injectSteps
    let pre_inv = json!({
        "hookEventName": "PreInvocation",
        "invocationNum": 0,
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "cwd": "/workspace/project",
        "lastUserInput": "<USER_REQUEST>\nRun cargo test\n</USER_REQUEST>"
    });
    let ctx_reply = Reply::Context {
        text: "Commit once a runnable step is complete.".into(),
    };
    let mut child2 = Command::new(bin)
        .args(["hook", "agy"])
        .env("AIGIT_AGENT_LOG", &log_path)
        .env(
            "AIGIT_AGENT_REPLY",
            serde_json::to_string(&ctx_reply).unwrap(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn aigit-agent PreInvocation");
    child2
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&pre_inv).unwrap())
        .expect("write PreInvocation payload");
    let out2 = child2.wait_with_output().expect("wait PreInvocation");
    assert!(out2.status.success());
    let stdout2: Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(
        stdout2,
        json!({
            "injectSteps": [
                {
                    "systemMessage": {
                        "systemMessage": "Commit once a runnable step is complete."
                    }
                }
            ]
        })
    );

    let logged2 = fs::read_to_string(&log_path).expect("read AIGIT_AGENT_LOG");
    let lines2: Vec<&str> = logged2.lines().collect();
    assert_eq!(lines2.len(), 2);
    let recorded2: HookEvent = serde_json::from_str(lines2[1]).unwrap();
    assert_eq!(recorded2.moment, Moment::BeforeModel);
}

#[test]
fn noop_output_keeps_agy_hooks_valid_on_bad_or_unused_input() {
    let bin = env!("CARGO_BIN_EXE_aigit-agent");

    for (hook, input, expected) in [
        ("PreToolUse", "not json", json!({"decision": "allow"})),
        (
            "PostInvocation",
            r#"{"hookEventName":"PostInvocation"}"#,
            json!({}),
        ),
    ] {
        let mut child = Command::new(bin)
            .args(["hook", "agy", hook])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn aigit-agent");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .expect("write hook payload");
        let output = child.wait_with_output().expect("wait aigit-agent");
        assert!(output.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            expected
        );
    }
}

#[test]
fn validate_and_smoke_install_plugin_package_with_agy_cli() {
    let tmp = TempDir::new("agy-home");
    let temp_home = tmp.path().join("home");
    fs::create_dir_all(&temp_home).expect("create isolated HOME");

    let pkg_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("packages/agy");
    assert!(pkg_dir.join("plugin.json").is_file());
    assert!(pkg_dir.join("hooks.json").is_file());
    assert!(pkg_dir.join("README.md").is_file());

    let validate = match Command::new("agy")
        .args(["plugin", "validate", "--strict", "--json"])
        .arg(&pkg_dir)
        .env("HOME", &temp_home)
        .env("USERPROFILE", &temp_home)
        .output()
    {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipping agy plugin validate: agy binary not on PATH");
            return;
        }
        Err(e) => panic!("failed to run agy plugin validate: {e}"),
    };

    assert!(
        validate.status.success(),
        "agy plugin validate failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&validate.stdout),
        String::from_utf8_lossy(&validate.stderr)
    );
    let report: Value =
        serde_json::from_slice(&validate.stdout).expect("parse validate --json output");
    assert_eq!(report["name"], json!("aigit-agent"));
    assert_eq!(report["components"]["hooks"], json!(1));
    assert_eq!(report["findings"], json!([]));

    // 在隔离的临时 HOME 中试装、确认、卸载
    let install = Command::new("agy")
        .args(["plugin", "install"])
        .arg(&pkg_dir)
        .env("HOME", &temp_home)
        .env("USERPROFILE", &temp_home)
        .output()
        .expect("run agy plugin install");
    assert!(
        install.status.success(),
        "agy plugin install failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );

    let list = Command::new("agy")
        .args(["plugin", "list", "--json"])
        .env("HOME", &temp_home)
        .env("USERPROFILE", &temp_home)
        .output()
        .expect("run agy plugin list --json");
    assert!(list.status.success());
    let listed: Value = serde_json::from_slice(&list.stdout).expect("parse plugin list --json");
    assert_eq!(listed[0]["name"], json!("aigit-agent"));
    assert_eq!(listed[0]["enabled"], json!(true));
    assert_eq!(listed[0]["hooks"], json!(["aigit"]));

    let uninstall = Command::new("agy")
        .args(["plugin", "uninstall", "aigit-agent"])
        .env("HOME", &temp_home)
        .env("USERPROFILE", &temp_home)
        .output()
        .expect("run agy plugin uninstall");
    assert!(uninstall.status.success());
}
